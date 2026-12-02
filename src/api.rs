use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

pub const DEFAULT_BASE_URL: &str = "https://api.mailersend.com/v1";
const MAX_RETRIES: u32 = 3;
// The largest page every list endpoint accepts. Fewer pages means fewer
// requests against the 60 per minute rate limit.
const PER_PAGE: u64 = 100;
// The MailerSend API requires limit >= 10.
const MIN_PER_PAGE: u64 = 10;
#[cfg(test)]
pub static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// An API error with full field-level validation details.
#[derive(Debug, Default)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
    pub errors: BTreeMap<String, Vec<String>>,
    pub raw_body: Option<Value>,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "API error {}: {}", self.status, self.message)?;
        for (field, msgs) in &self.errors {
            for msg in msgs {
                write!(f, "\n  {field}: {msg}")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    fn from_body(status: u16, body: &[u8]) -> Self {
        let mut err = ApiError {
            status,
            ..ApiError::default()
        };
        if !body.is_empty() {
            if let Ok(parsed) = serde_json::from_slice::<Value>(body) {
                if let Some(msg) = parsed.get("message").and_then(Value::as_str) {
                    err.message = msg.to_string();
                }
                if let Some(fields) = parsed.get("errors").and_then(Value::as_object) {
                    for (field, msgs) in fields {
                        let msgs: Vec<String> = msgs
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        if !msgs.is_empty() {
                            err.errors.insert(field.clone(), msgs);
                        }
                    }
                }
                err.raw_body = Some(parsed);
            }
        }
        if err.message.is_empty() {
            err.message = format!("HTTP {status}");
        }
        err
    }
}

/// A successful API response with headers and parsed JSON body.
pub struct ApiResponse {
    pub body: Value,
    headers: Vec<(String, String)>,
}

impl ApiResponse {
    /// Case-insensitive response header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// MailerSend API client with retry, rate-limit handling, verbose logging,
/// and base URL override.
#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    token: String,
    base_url: String,
    verbose: bool,
    /// Off for requests whose response carries a credential.
    log_body: bool,
    user_agent: String,
    /// One "second" of backoff; tests shrink it.
    backoff_unit: Duration,
}

/// What to do with a failed attempt.
enum Next {
    Retry(u64),
    Fail,
}

/// Only GET, PUT and DELETE are safe to repeat. POST creates or sends
/// (email, bulk email, SMS, WhatsApp, resends), and the API has no
/// idempotency key, so a retried POST can deliver twice.
fn idempotent(method: &str) -> bool {
    !method.eq_ignore_ascii_case("POST")
}

/// Decides on a failed status. Both 429 kinds mean the request was not
/// processed, but the daily quota one (#MS42901) only resets at midnight
/// UTC, so waiting a minute and retrying is pointless.
fn on_status(
    method: &str,
    status: u16,
    body: &[u8],
    retry_after: Option<u64>,
    attempt: u32,
) -> Next {
    let backoff = 1u64 << attempt;
    if status == 429 {
        if is_quota_error(body) {
            return Next::Fail;
        }
        return Next::Retry(retry_after.unwrap_or(backoff));
    }
    if status >= 500 && idempotent(method) {
        return Next::Retry(backoff);
    }
    Next::Fail
}

fn is_quota_error(body: &[u8]) -> bool {
    String::from_utf8_lossy(body).contains("#MS42901")
}

/// A transport error on a POST is retried only when the request cannot
/// have reached the server.
fn on_transport(method: &str, kind: ureq::ErrorKind) -> bool {
    idempotent(method)
        || matches!(
            kind,
            ureq::ErrorKind::Dns | ureq::ErrorKind::ConnectionFailed
        )
}

/// The first deprecation warning of this run. The client only stores it:
/// printing from here would draw over the dashboard while it owns the
/// screen. `cli::run` prints it once the command is done.
static DEPRECATION: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Takes the stored deprecation warning, if a response carried one.
pub fn take_deprecation_warning() -> Option<String> {
    DEPRECATION.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// The API sends Deprecation, Sunset and Link for 90 days before a version
/// is retired. Warn once per run, on stderr, so stdout stays clean.
fn deprecation_warning(headers: &[(String, String)]) -> Option<String> {
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    if get("Sunset").is_none() && get("Deprecation").is_none() {
        return None;
    }
    let version = get("X-MailerSend-Api-Version-Resolved").unwrap_or("in use");
    let mut msg = format!("warning: MailerSend API version {version} is deprecated");
    if let Some(sunset) = get("Sunset") {
        msg.push_str(&format!(" and will be retired on {sunset}"));
    }
    msg.push('.');
    if let Some(link) = get("Link") {
        let url = link
            .split(';')
            .next()
            .unwrap_or(link)
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>');
        msg.push_str(&format!(" See {url}"));
    }
    msg.push_str(" Update the CLI to a newer release.");
    Some(msg)
}

impl Client {
    pub fn new(token: String, verbose: bool) -> Self {
        let base_url = std::env::var("MAILERSEND_API_BASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        Client {
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(30))
                .build(),
            token,
            base_url,
            verbose,
            log_body: true,
            user_agent: format!("mailersend-cli/{}", crate::cli::VERSION),
            backoff_unit: Duration::from_secs(1),
        }
    }

    /// Keeps response bodies out of the `--verbose` log. For calls that return
    /// a token or a password.
    pub fn without_body_log(mut self) -> Self {
        self.log_body = false;
        self
    }

    /// The `--verbose` line for a response body, if it should be shown.
    fn body_log(&self, body: &[u8]) -> Option<String> {
        (self.verbose && !body.is_empty()).then(|| match self.log_body {
            true => format!("<-- body: {}", String::from_utf8_lossy(body)),
            false => "<-- body: hidden, it carries a credential".to_string(),
        })
    }

    #[cfg(test)]
    pub fn with_backoff_unit(mut self, unit: Duration) -> Self {
        self.backoff_unit = unit;
        self
    }

    fn sleep(&self, units: u64) {
        std::thread::sleep(self.backoff_unit * u32::try_from(units).unwrap_or(u32::MAX));
    }

    /// Performs a request and returns status, headers, and body. `path`
    /// starts with `/` (e.g. `/domains`). Body is `Value::Null` for 204/202
    /// empty responses. API errors surface as [`ApiError`] via `anyhow`.
    pub fn request_full(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<ApiResponse> {
        let url = format!("{}{}", self.base_url, path);
        let body_bytes = body
            .map(serde_json::to_vec)
            .transpose()
            .context("failed to marshal request body")?;

        if self.verbose {
            let qs = if query.is_empty() {
                String::new()
            } else {
                let mut s = String::from("?");
                for (i, (k, v)) in query.iter().enumerate() {
                    if i > 0 {
                        s.push('&');
                    }
                    s.push_str(k);
                    s.push('=');
                    s.push_str(v);
                }
                s
            };
            eprintln!("--> {method} {url}{qs}");
            if let Some(b) = &body_bytes {
                eprintln!("--> body: {}", String::from_utf8_lossy(b));
            }
        }

        let mut last_transport_err: Option<ureq::Transport> = None;

        for attempt in 0..=MAX_RETRIES {
            let mut req = self
                .agent
                .request(method, &url)
                .set("Authorization", &format!("Bearer {}", self.token))
                .set("User-Agent", &self.user_agent)
                .set("Content-Type", "application/json")
                .set("Accept", "application/json");
            for (k, v) in query {
                req = req.query(k, v);
            }

            let result = match &body_bytes {
                Some(b) => req.send_bytes(b),
                None => req.call(),
            };

            let (status, resp) = match result {
                Ok(resp) => (resp.status(), resp),
                Err(ureq::Error::Status(code, resp)) => (code, resp),
                Err(ureq::Error::Transport(t)) => {
                    if self.verbose {
                        eprintln!("<-- error: {t}");
                    }
                    let retry = attempt < MAX_RETRIES && on_transport(method, t.kind());
                    last_transport_err = Some(t);
                    if retry {
                        self.sleep(1 << attempt);
                        continue;
                    }
                    break;
                }
            };

            if self.verbose {
                eprintln!("<-- {status} {}", resp.status_text());
            }

            let retry_after = resp
                .header("Retry-After")
                .and_then(|v| v.parse::<u64>().ok());
            let headers: Vec<(String, String)> = resp
                .headers_names()
                .into_iter()
                .filter_map(|name| resp.header(&name).map(|v| (name.clone(), v.to_string())))
                .collect();
            let mut resp_body = Vec::new();
            resp.into_reader()
                .take(10 << 20)
                .read_to_end(&mut resp_body)
                .context("failed to read response body")?;

            if let Some(line) = self.body_log(&resp_body) {
                eprintln!("{line}");
            }

            if let Some(w) = deprecation_warning(&headers) {
                DEPRECATION
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_or_insert(w);
            }

            if status >= 400 {
                if attempt < MAX_RETRIES {
                    if let Next::Retry(wait) =
                        on_status(method, status, &resp_body, retry_after, attempt)
                    {
                        if self.verbose {
                            eprintln!("    retrying in {wait}s...");
                        }
                        self.sleep(wait);
                        continue;
                    }
                }
                let mut err = ApiError::from_body(status, &resp_body);
                if status == 429 && is_quota_error(&resp_body) {
                    let reset = headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("x-apiquota-reset"))
                        .map(|(_, v)| v.as_str())
                        .unwrap_or("midnight UTC");
                    err.message = format!("{} The daily quota resets at {reset}.", err.message);
                }
                return Err(err.into());
            }

            let body = if resp_body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&resp_body).context("failed to decode response")?
            };
            return Ok(ApiResponse { body, headers });
        }

        let err = last_transport_err.expect("transport error recorded");
        if on_transport(method, err.kind()) {
            Err(anyhow::anyhow!(
                "request failed after {MAX_RETRIES} retries: {err}"
            ))
        } else {
            Err(anyhow::anyhow!(
                "request failed: {err}. It was not retried because it may have reached the \
                 server; check before sending again."
            ))
        }
    }

    /// Like [`request_full`](Self::request_full) but returns only the body.
    pub fn request(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Value> {
        Ok(self.request_full(method, path, query, body)?.body)
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        self.request("GET", path, &[], None)
    }

    pub fn get_with(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        self.request("GET", path, query, None)
    }

    pub fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.request("POST", path, &[], Some(body))
    }

    pub fn put(&self, path: &str, body: &Value) -> Result<Value> {
        self.request("PUT", path, &[], Some(body))
    }

    pub fn delete(&self, path: &str) -> Result<Value> {
        self.request("DELETE", path, &[], None)
    }
}

/// Fetches all pages of a page-numbered endpoint (`?page=N&limit=M`),
/// following `links.next`. `limit == 0` fetches everything. The MailerSend
/// API enforces a minimum page size of 10.
pub fn fetch_all_paged(
    client: &Client,
    path: &str,
    query: &[(&str, String)],
    limit: u64,
) -> Result<Vec<Value>> {
    let mut per = if limit > 0 && limit < PER_PAGE {
        limit
    } else {
        PER_PAGE
    };
    if per < MIN_PER_PAGE {
        per = MIN_PER_PAGE;
    }

    let mut all = Vec::new();
    let mut page: u64 = 1;
    loop {
        let mut q: Vec<(&str, String)> = query.to_vec();
        q.push(("page", page.to_string()));
        q.push(("limit", per.to_string()));
        let body = client.get_with(path, &q)?;
        let items: Vec<Value> = body
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let got = items.len() as u64;
        for item in items {
            all.push(item);
            if limit > 0 && all.len() as u64 >= limit {
                return Ok(all);
            }
        }
        let has_next = body
            .get("links")
            .and_then(|l| l.get("next"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if !has_next || got == 0 {
            return Ok(all);
        }
        page += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Mock, Reply};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn counter() -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let c = Arc::new(AtomicUsize::new(0));
        (c.clone(), c)
    }

    #[test]
    fn server_error_on_email_send_is_not_retried() {
        let mock = Mock::scripted(|_| Reply::status(500, json!({"message": "Server Error"})));

        let err = mock
            .client
            .request_full("POST", "/email", &[], Some(&json!({"to": []})))
            .err()
            .expect("error");

        let reqs = mock.finish();
        assert_eq!(reqs.len(), 1, "a send must not be repeated: {reqs:?}");
        let api = err.downcast_ref::<ApiError>().expect("ApiError");
        assert_eq!(api.status, 500);
    }

    #[test]
    fn server_error_on_get_is_retried() {
        let mock = Mock::scripted(|_| Reply::status(503, json!({"message": "Unavailable"})));

        assert!(mock.client.get("/domains").is_err());

        assert_eq!(mock.finish().len(), MAX_RETRIES as usize + 1);
    }

    #[test]
    fn rate_limit_429_is_retried_after_retry_after() {
        let (calls, c) = counter();
        let mock = Mock::scripted(move |_| {
            if c.fetch_add(1, Ordering::SeqCst) == 0 {
                Reply::status(
                    429,
                    json!({"message": "Your account reached its rate limit of 60 requests/min. #MS42903"}),
                )
                .header("retry-after", "1")
            } else {
                Reply::json(json!({"data": []}))
            }
        });

        // A send is retried on a rate limit: the request was not processed.
        mock.client
            .request_full("POST", "/email", &[], Some(&json!({})))
            .expect("second attempt succeeds");

        assert_eq!(mock.finish().len(), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn quota_429_fails_at_once_with_reset_time() {
        let mock = Mock::scripted(|_| {
            Reply::status(
                429,
                json!({"message": "Your account reached its API daily quota limit. Upgrade to increase it. #MS42901"}),
            )
            .header("retry-after", "59")
            .header("x-apiquota-remaining", "0")
            .header("x-apiquota-reset", "2026-12-02T00:00:00Z")
        });

        let err = mock.client.get("/domains").expect_err("error");

        assert_eq!(mock.finish().len(), 1, "no retry on the daily quota");
        let msg = err.to_string();
        assert!(msg.contains("#MS42901"), "got {msg}");
        assert!(msg.contains("resets at 2026-12-02T00:00:00Z"), "got {msg}");
    }

    #[test]
    fn client_errors_are_not_retried() {
        let mock = Mock::scripted(|_| Reply::status(422, json!({"message": "invalid"})));
        assert!(mock.client.get("/domains").is_err());
        assert_eq!(mock.finish().len(), 1);
    }

    #[test]
    fn deprecation_headers_build_a_warning() {
        let h = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(
            deprecation_warning(&h(&[("Content-Type", "application/json")])),
            None
        );

        let w = deprecation_warning(&h(&[
            ("Deprecation", "@1819843200"),
            ("Sunset", "Wed, 01 Dec 2027 00:00:00 GMT"),
            (
                "Link",
                "<https://developers.mailersend.com/api/changelog>; rel=\"sunset\"",
            ),
            ("X-MailerSend-Api-Version-Resolved", "2026-10"),
        ]))
        .expect("warning");
        assert!(w.contains("2026-10"), "{w}");
        assert!(w.contains("Wed, 01 Dec 2027 00:00:00 GMT"), "{w}");
        assert!(
            w.contains("https://developers.mailersend.com/api/changelog"),
            "{w}"
        );
    }

    #[test]
    fn sunset_response_still_returns_the_body() {
        let mock = Mock::scripted(|_| {
            Reply::json(json!({"data": {"id": "d1"}}))
                .header("Sunset", "Wed, 01 Dec 2027 00:00:00 GMT")
        });
        let body = mock.client.get("/domains/d1").unwrap();
        mock.finish();
        assert_eq!(body, json!({"data": {"id": "d1"}}));
        let w = take_deprecation_warning().expect("warning is kept for later");
        assert!(w.contains("Wed, 01 Dec 2027"), "{w}");
        assert!(take_deprecation_warning().is_none(), "taken once");
    }

    #[test]
    fn transport_retry_rules() {
        assert!(on_transport("GET", ureq::ErrorKind::Io));
        assert!(on_transport("POST", ureq::ErrorKind::Dns));
        assert!(on_transport("POST", ureq::ErrorKind::ConnectionFailed));
        assert!(!on_transport("POST", ureq::ErrorKind::Io));
    }

    #[test]
    fn paging_follows_links_next_and_stops_at_limit() {
        let mock = Mock::scripted(|cap| {
            let page: u64 = cap
                .query_values("page")
                .first()
                .and_then(|p| p.parse().ok())
                .unwrap_or(1);
            let next = if page < 3 {
                json!(format!("p{}", page + 1))
            } else {
                json!(null)
            };
            let data: Vec<_> = (0..10)
                .map(|i| json!({"id": format!("{page}-{i}")}))
                .collect();
            Reply::json(json!({"data": data, "links": {"next": next}}))
        });

        let all = fetch_all_paged(&mock.client, "/domains", &[], 0).unwrap();
        let first = fetch_all_paged(&mock.client, "/domains", &[], 15).unwrap();

        let reqs = mock.finish();
        assert_eq!(all.len(), 30);
        assert_eq!(first.len(), 15);
        assert_eq!(reqs.len(), 5, "3 pages for all, 2 for the first 15");
    }

    #[test]
    fn paging_stops_on_an_empty_page() {
        let mock = Mock::scripted(|_| Reply::json(json!({"data": [], "links": {"next": "more"}})));
        assert!(fetch_all_paged(&mock.client, "/domains", &[], 0)
            .unwrap()
            .is_empty());
        assert_eq!(mock.finish().len(), 1);
    }

    #[test]
    fn listing_100_items_takes_one_request() {
        let mock = Mock::scripted(|cap| {
            assert_eq!(cap.query_values("limit"), vec!["100"]);
            let data: Vec<_> = (0..100).map(|i| json!({"id": i})).collect();
            Reply::json(json!({"data": data, "links": {"next": null}}))
        });

        let all = fetch_all_paged(&mock.client, "/templates", &[], 0).unwrap();

        assert_eq!(all.len(), 100);
        assert_eq!(mock.finish().len(), 1);
    }

    #[test]
    fn verbose_log_leaves_out_the_body_when_asked() {
        let verbose = Client::new("t".into(), true);
        assert_eq!(
            verbose.body_log(b"{\"password\":\"s3cret\"}").as_deref(),
            Some("<-- body: {\"password\":\"s3cret\"}")
        );

        let hidden = verbose.without_body_log();
        let line = hidden
            .body_log(b"{\"password\":\"s3cret\"}")
            .expect("a line");
        assert!(!line.contains("s3cret"), "{line}");
        assert!(line.contains("hidden"), "{line}");

        assert_eq!(Client::new("t".into(), false).body_log(b"x"), None);
    }
}
