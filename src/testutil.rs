//! Shared HTTP mock for command tests.

use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

use serde_json::Value;

use crate::api::{Client, ENV_LOCK};

/// One request the mock received.
#[derive(Debug, Clone)]
pub struct Captured {
    pub method: String,
    pub url: String,
    pub body: String,
}

impl Captured {
    pub fn path(&self) -> &str {
        self.url.split('?').next().unwrap_or_default()
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("request body is JSON")
    }

    /// Decoded query pairs, in order.
    pub fn query(&self) -> Vec<(String, String)> {
        let Some((_, qs)) = self.url.split_once('?') else {
            return Vec::new();
        };
        qs.split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (decode(k), decode(v))
            })
            .collect()
    }

    pub fn query_values(&self, key: &str) -> Vec<String> {
        self.query()
            .into_iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v)
            .collect()
    }
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A local HTTP server that answers every request with the JSON the
/// `respond` closure returns for its path, and records each request.
pub struct Mock {
    server: Arc<tiny_http::Server>,
    rx: mpsc::Receiver<Captured>,
    handle: JoinHandle<()>,
    pub client: Client,
    /// `http://127.0.0.1:<port>`, for code that builds its own URLs.
    pub base: String,
}

impl Mock {
    pub fn start<F>(respond: F) -> Self
    where
        F: Fn(&str) -> Value + Send + 'static,
    {
        Self::scripted(move |cap| Reply::json(respond(cap.path())))
    }

    /// Answers each request with whatever `respond` returns for it, with
    /// any status and headers. The client gets a 1 ms backoff unit.
    pub fn scripted<F>(respond: F) -> Self
    where
        F: Fn(&Captured) -> Reply + Send + 'static,
    {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind mock"));
        let base = format!("http://{}", server.server_addr().to_ip().expect("ip addr"));
        let (tx, rx) = mpsc::channel();
        let srv = server.clone();
        let handle = std::thread::spawn(move || {
            for mut req in srv.incoming_requests() {
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let cap = Captured {
                    method: req.method().to_string(),
                    url: req.url().to_string(),
                    body,
                };
                let reply = respond(&cap);
                let _ = tx.send(cap);
                let mut resp =
                    tiny_http::Response::from_string(reply.body).with_status_code(reply.status);
                for (k, v) in reply.headers {
                    resp = resp.with_header(
                        tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()).expect("header"),
                    );
                }
                let _ = req.respond(resp);
            }
        });
        let client = local_client(&base).with_backoff_unit(std::time::Duration::from_millis(1));
        Mock {
            server,
            rx,
            handle,
            client,
            base,
        }
    }

    /// Answers every request with the same body.
    pub fn fixed(body: Value) -> Self {
        Self::start(move |_| body.clone())
    }

    /// Stops the server and returns every request it served.
    pub fn finish(self) -> Vec<Captured> {
        self.server.unblock();
        let _ = self.handle.join();
        self.rx.try_iter().collect()
    }
}

/// A scripted response.
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Reply {
    pub fn json(body: Value) -> Self {
        Reply {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.to_string(),
        }
    }

    pub fn status(status: u16, body: Value) -> Self {
        Reply {
            status,
            ..Reply::json(body)
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// An empty single-page list response.
pub fn empty_page() -> Value {
    serde_json::json!({ "data": [], "links": { "next": null }, "meta": {} })
}

pub fn ctx(json: bool) -> crate::cli::Ctx {
    crate::cli::Ctx {
        profile: None,
        verbose: false,
        json,
    }
}

/// Proxy variables `http::agent` reads.
const PROXY_VARS: [&str; 6] = [
    "http_proxy",
    "HTTP_PROXY",
    "https_proxy",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
];

/// Unsets the proxy variables until dropped, so requests to a local mock
/// never go to a proxy from the developer's or the CI's environment. Hold
/// `ENV_LOCK` while it lives.
pub struct NoProxyEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl NoProxyEnv {
    pub fn new() -> Self {
        NoProxyEnv(
            PROXY_VARS
                .into_iter()
                .map(|k| {
                    let old = std::env::var_os(k);
                    std::env::remove_var(k);
                    (k, old)
                })
                .collect(),
        )
    }
}

impl Drop for NoProxyEnv {
    fn drop(&mut self) {
        for (k, v) in self.0.drain(..) {
            if let Some(v) = v {
                std::env::set_var(k, v);
            }
        }
    }
}

/// A client for a local mock at `base`. Call it while holding `ENV_LOCK`.
fn local_client_locked(base: &str) -> Client {
    let _no_proxy = NoProxyEnv::new();
    std::env::set_var("MAILERSEND_API_BASE_URL", base);
    let client = Client::new("test-token".into(), false);
    std::env::remove_var("MAILERSEND_API_BASE_URL");
    client
}

/// A client for a local mock at `base`, whatever proxy the environment sets.
pub fn local_client(base: &str) -> Client {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    local_client_locked(base)
}

/// Runs `f` with the config stored in a fresh temporary directory.
pub fn with_config_dir<T>(f: impl FnOnce() -> T) -> T {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!(
        "ms-cli-cfg-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp config dir");
    let old = std::env::var_os("XDG_CONFIG_HOME");
    std::env::set_var("XDG_CONFIG_HOME", &dir);
    let out = {
        // Commands run here build their own agents for the local mock.
        let _no_proxy = NoProxyEnv::new();
        f()
    };
    match old {
        Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
        None => std::env::remove_var("XDG_CONFIG_HOME"),
    }
    let _ = std::fs::remove_dir_all(&dir);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn no_proxy_env_unsets_the_proxy_variables_and_puts_them_back() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved: Vec<_> = PROXY_VARS
            .iter()
            .map(|k| (*k, std::env::var_os(k)))
            .collect();
        for k in PROXY_VARS {
            std::env::remove_var(k);
        }
        std::env::set_var("https_proxy", "http://127.0.0.1:9");

        let inside = {
            let _np = NoProxyEnv::new();
            PROXY_VARS.map(std::env::var_os)
        };
        let after = (std::env::var("https_proxy"), std::env::var_os("ALL_PROXY"));

        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        assert!(inside.iter().all(Option::is_none), "{inside:?}");
        assert_eq!(after.0.as_deref(), Ok("http://127.0.0.1:9"));
        assert_eq!(after.1, None);
    }

    #[test]
    fn local_clients_ignore_a_proxy_in_the_environment() {
        let mock = Mock::fixed(json!({"data": []}));
        let client = {
            let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let old = std::env::var_os("http_proxy");
            // Nothing listens on port 9.
            std::env::set_var("http_proxy", "http://127.0.0.1:9");
            let client = local_client_locked(&mock.base);
            match old {
                Some(v) => std::env::set_var("http_proxy", v),
                None => std::env::remove_var("http_proxy"),
            }
            client
        };

        let res = client.get("/domains");

        assert!(res.is_ok(), "{res:?}");
        assert_eq!(mock.finish().len(), 1);
    }
}
