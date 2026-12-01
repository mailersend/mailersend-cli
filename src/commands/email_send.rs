//! `email send`: flags for every field of `POST /email`, or a full request
//! body from `--json-file`.

use std::io::Read;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use clap::Args;
use serde_json::{json, Map, Value};

use crate::api::{ApiResponse, Client};
use crate::cli::Ctx;
use crate::output;
use crate::prompt;
use crate::util::jstr;

const MAX_TO: usize = 50;
const MAX_CC: usize = 10;
const MAX_BCC: usize = 10;

/// Flags that build the request body; `--json-file` cannot be combined with them.
const BODY_FLAGS: [&str; 29] = [
    "from",
    "from_name",
    "to",
    "to_name",
    "cc",
    "bcc",
    "reply_to",
    "reply_to_name",
    "subject",
    "text",
    "html",
    "html_file",
    "text_file",
    "template_id",
    "tags",
    "send_at",
    "track_clicks",
    "track_opens",
    "track_content",
    "attach",
    "inline",
    "var",
    "personalization_file",
    "language",
    "header",
    "list_unsubscribe",
    "in_reply_to",
    "references",
    "precedence_bulk",
];

#[derive(Args, Default)]
#[command(long_about = "Send an email via the MailerSend API.\n\n\
Addresses take \"email\" or \"Name <email>\". --to, --cc and --bcc can be repeated or \
comma-separated: up to 50 to, 10 cc and 10 bcc (1 each until the account is approved).\n\n\
Use --json-file to send a complete request body as documented for POST /v1/email.")]
pub struct SendArgs {
    /// sender email address
    #[arg(long, default_value = "")]
    from: String,
    /// sender name
    #[arg(long, default_value = "")]
    from_name: String,
    /// recipient, "email" or "Name <email>"; repeat or comma-separate, max 50 (required)
    #[arg(long)]
    to: Vec<String>,
    /// recipient name when a single --to has none
    #[arg(long, default_value = "")]
    to_name: String,
    /// CC recipient, "email" or "Name <email>"; repeat or comma-separate, max 10
    #[arg(long)]
    cc: Vec<String>,
    /// BCC recipient, "email" or "Name <email>"; repeat or comma-separate, max 10
    #[arg(long)]
    bcc: Vec<String>,
    /// reply-to address, "email" or "Name <email>"
    #[arg(long, default_value = "")]
    reply_to: String,
    /// reply-to name
    #[arg(long, default_value = "")]
    reply_to_name: String,
    /// email subject
    #[arg(long, default_value = "")]
    subject: String,
    /// plain text body
    #[arg(long, default_value = "")]
    text: String,
    /// HTML body
    #[arg(long, default_value = "")]
    html: String,
    /// path to file containing HTML body
    #[arg(long, default_value = "")]
    html_file: String,
    /// path to file containing plain text body
    #[arg(long, default_value = "")]
    text_file: String,
    /// template ID to use
    #[arg(long, default_value = "")]
    template_id: String,
    /// email tags, comma-separated (max 5)
    #[arg(long, value_delimiter = ',')]
    tags: Vec<String>,
    /// schedule: unix timestamp or ISO 8601 like 2026-12-01T10:00:00Z (max 72h ahead)
    #[arg(long, default_value = "")]
    send_at: String,
    /// click tracking on or off (--track-clicks=false); default: domain setting
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    track_clicks: Option<bool>,
    /// open tracking on or off (--track-opens=false); default: domain setting
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    track_opens: Option<bool>,
    /// content tracking on or off (--track-content=false); default: domain setting
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    track_content: Option<bool>,
    /// attach a file; repeat for several (25 MB total)
    #[arg(long, value_name = "PATH")]
    attach: Vec<String>,
    /// inline image as CID=PATH, used in HTML as <img src="cid:CID">; repeat for several
    #[arg(long, value_name = "CID=PATH")]
    inline: Vec<String>,
    /// personalization variable KEY=VALUE for every recipient, used as {{KEY}}; repeat
    #[arg(
        long,
        value_name = "KEY=VALUE",
        conflicts_with = "personalization_file"
    )]
    var: Vec<String>,
    /// JSON file with the personalization array, for values per recipient
    #[arg(long)]
    personalization_file: Option<String>,
    /// template translation to use (de, en, es, fr, it, lt, nl, pl, pt-BR)
    #[arg(long, default_value = "")]
    language: String,
    /// custom header "Name: value"; repeat for several (Professional and Enterprise)
    #[arg(long, value_name = "NAME: VALUE")]
    header: Vec<String>,
    /// List-Unsubscribe header value (Professional and Enterprise)
    #[arg(long, default_value = "")]
    list_unsubscribe: String,
    /// Message-ID this email replies to
    #[arg(long, default_value = "")]
    in_reply_to: String,
    /// Message-IDs this email references, comma-separated
    #[arg(long, value_delimiter = ',')]
    references: Vec<String>,
    /// set or clear the Precedence: bulk header, overriding the domain setting
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    precedence_bulk: Option<bool>,
    /// JSON file with a complete request body; no other body flags allowed
    #[arg(long, conflicts_with_all = BODY_FLAGS)]
    json_file: Option<String>,
}

pub fn send(ctx: &Ctx, client: &Client, args: SendArgs) -> Result<()> {
    let body = match &args.json_file {
        Some(path) => read_json_file(path)?,
        None => build_body(prompt_missing(args)?)?,
    };
    let resp = client.request_full("POST", "/email", &[], Some(&body))?;
    report(ctx, &resp)
}

fn read_json_file(path: &str) -> Result<Value> {
    let raw = std::fs::read_to_string(path).with_context(|| format!("failed to read {path}"))?;
    let body: Value = serde_json::from_str(&raw).context("--json-file is not valid JSON")?;
    if !body.is_object() {
        bail!("--json-file must hold a JSON object");
    }
    Ok(body)
}

/// Fills required values from prompts or stdin, as `email send` always did.
fn prompt_missing(mut a: SendArgs) -> Result<SendArgs> {
    if a.to.iter().all(|t| t.trim().is_empty()) {
        a.to = vec![prompt::require_arg("", "to", "Recipient email address")?];
    }
    if a.from.is_empty() && prompt::is_interactive() {
        a.from = prompt::input("Sender email address", "")?;
    }
    if a.subject.is_empty() && prompt::is_interactive() {
        a.subject = prompt::input("Subject", "")?;
    }
    let no_content = a.html.is_empty()
        && a.text.is_empty()
        && a.html_file.is_empty()
        && a.text_file.is_empty()
        && a.template_id.is_empty();
    if no_content && prompt::is_interactive() {
        let options = vec![
            "text".to_string(),
            "html".to_string(),
            "template-id".to_string(),
        ];
        match prompt::select_labeled("Email content type", options.clone(), options)?.as_str() {
            "text" => a.text = prompt::input("Plain text body", "")?,
            "html" => a.html = prompt::input("HTML body", "")?,
            "template-id" => a.template_id = prompt::input("Template ID", "")?,
            _ => {}
        }
    } else if no_content {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| anyhow!("failed to read stdin: {e}"))?;
        a.html = buf;
    }
    Ok(a)
}

/// Splits "Name <email>" or "email" into (email, name).
fn parse_address(s: &str) -> (String, String) {
    let s = s.trim();
    if let (Some(open), true) = (s.rfind('<'), s.ends_with('>')) {
        let email = s[open + 1..s.len() - 1].trim().to_string();
        let name = s[..open].trim().trim_matches('"').trim().to_string();
        return (email, name);
    }
    (s.to_string(), String::new())
}

fn address(email: &str, name: &str) -> Value {
    let mut v = json!({ "email": email });
    if !name.is_empty() {
        v["name"] = json!(name);
    }
    v
}

/// Splits on commas outside double quotes and angle brackets, so
/// `"Doe, J" <j@x.com>,b@x.com` is two addresses. Clap's value_delimiter
/// would split inside the quoted name.
fn split_addresses(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut angle) = (false, false);
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' if !quoted && !angle => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    parts.push(cur);
    parts
}

fn addresses(values: &[String], flag: &str, max: usize) -> Result<Vec<Value>> {
    let list: Vec<Value> = values
        .iter()
        .flat_map(|v| split_addresses(v))
        .filter(|v| !v.trim().is_empty())
        .map(|v| {
            let (email, name) = parse_address(&v);
            address(&email, &name)
        })
        .collect();
    if list.len() > max {
        bail!("--{flag} takes at most {max} addresses, got {}", list.len());
    }
    Ok(list)
}

/// Unix timestamp, or an ISO 8601 / RFC 3339 date that is sent as a timestamp.
fn parse_send_at(s: &str) -> Result<i64> {
    if let Ok(ts) = s.parse::<i64>() {
        return Ok(ts);
    }
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.timestamp())
        .map_err(|_| {
            anyhow!("--send-at {s:?}: use a unix timestamp or ISO 8601 like 2026-12-01T10:00:00Z")
        })
}

fn attachment(path: &str, disposition: &str, id: Option<&str>) -> Result<Value> {
    let bytes = std::fs::read(path).with_context(|| format!("failed to read attachment {path}"))?;
    let filename = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("attachment {path} has no file name"))?;
    let mut a = json!({
        "content": base64::engine::general_purpose::STANDARD.encode(bytes),
        "filename": filename,
        "disposition": disposition,
    });
    if let Some(id) = id {
        a["id"] = json!(id);
    }
    Ok(a)
}

fn split_pair<'a>(s: &'a str, sep: char, flag: &str, form: &str) -> Result<(&'a str, &'a str)> {
    s.split_once(sep)
        .map(|(k, v)| (k.trim(), v.trim()))
        .filter(|(k, _)| !k.is_empty())
        .ok_or_else(|| anyhow!("--{flag} {s:?}: use {form}"))
}

fn build_body(a: SendArgs) -> Result<Value> {
    let mut to = addresses(&a.to, "to", MAX_TO)?;
    if to.is_empty() {
        bail!("--to is required");
    }
    if to.len() == 1 && !a.to_name.is_empty() && to[0].get("name").is_none() {
        to[0]["name"] = json!(a.to_name);
    }

    let mut body = json!({ "to": to });
    if !a.from.is_empty() {
        body["from"] = address(&a.from, &a.from_name);
    }
    let cc = addresses(&a.cc, "cc", MAX_CC)?;
    if !cc.is_empty() {
        body["cc"] = json!(cc);
    }
    let bcc = addresses(&a.bcc, "bcc", MAX_BCC)?;
    if !bcc.is_empty() {
        body["bcc"] = json!(bcc);
    }
    if !a.reply_to.is_empty() {
        let (email, mut name) = parse_address(&a.reply_to);
        if name.is_empty() {
            name = a.reply_to_name.clone();
        }
        body["reply_to"] = address(&email, &name);
    }

    let mut html = a.html;
    let mut text = a.text;
    if !a.html_file.is_empty() {
        html = std::fs::read_to_string(&a.html_file)
            .map_err(|e| anyhow!("failed to read HTML file: {e}"))?;
    }
    if !a.text_file.is_empty() {
        text = std::fs::read_to_string(&a.text_file)
            .map_err(|e| anyhow!("failed to read text file: {e}"))?;
    }
    for (key, value) in [
        ("subject", &a.subject),
        ("html", &html),
        ("text", &text),
        ("template_id", &a.template_id),
        ("language", &a.language),
        ("list_unsubscribe", &a.list_unsubscribe),
        ("in_reply_to", &a.in_reply_to),
    ] {
        if !value.is_empty() {
            body[key] = json!(value);
        }
    }

    let tags: Vec<&String> = a.tags.iter().filter(|t| !t.is_empty()).collect();
    if !tags.is_empty() {
        body["tags"] = json!(tags);
    }
    let references: Vec<&String> = a.references.iter().filter(|r| !r.is_empty()).collect();
    if !references.is_empty() {
        body["references"] = json!(references);
    }
    if !a.send_at.is_empty() {
        body["send_at"] = json!(parse_send_at(&a.send_at)?);
    }
    if let Some(v) = a.precedence_bulk {
        body["precedence_bulk"] = json!(v);
    }

    let mut settings = Map::new();
    for (key, value) in [
        ("track_clicks", a.track_clicks),
        ("track_opens", a.track_opens),
        ("track_content", a.track_content),
    ] {
        if let Some(v) = value {
            settings.insert(key.to_string(), json!(v));
        }
    }
    if !settings.is_empty() {
        body["settings"] = Value::Object(settings);
    }

    let mut attachments = Vec::new();
    for path in &a.attach {
        attachments.push(attachment(path, "attachment", None)?);
    }
    for spec in &a.inline {
        let (cid, path) = split_pair(spec, '=', "inline", "CID=PATH")?;
        attachments.push(attachment(path, "inline", Some(cid))?);
    }
    if !attachments.is_empty() {
        body["attachments"] = json!(attachments);
    }

    let mut headers = Vec::new();
    for h in &a.header {
        let (name, value) = split_pair(h, ':', "header", "\"Name: value\"")?;
        headers.push(json!({ "name": name, "value": value }));
    }
    if !headers.is_empty() {
        body["headers"] = json!(headers);
    }

    if let Some(path) = &a.personalization_file {
        let raw =
            std::fs::read_to_string(path).with_context(|| format!("failed to read {path}"))?;
        let p: Value =
            serde_json::from_str(&raw).context("personalization file is not valid JSON")?;
        if !p.is_array() {
            bail!("the personalization file must hold a JSON array");
        }
        body["personalization"] = p;
    } else if !a.var.is_empty() {
        let mut data = Map::new();
        for v in &a.var {
            let (key, value) = split_pair(v, '=', "var", "KEY=VALUE")?;
            if key.contains('.') {
                bail!("--var key {key:?} cannot contain a dot");
            }
            data.insert(key.to_string(), json!(value));
        }
        let per: Vec<Value> = body["to"]
            .as_array()
            .map(|to| {
                to.iter()
                    .map(|r| json!({ "email": r["email"], "data": data }))
                    .collect()
            })
            .unwrap_or_default();
        body["personalization"] = json!(per);
    }

    Ok(body)
}

/// One line per suppression warning in a 202 body.
fn warnings(body: &Value) -> Vec<String> {
    body["warnings"]
        .as_array()
        .map(|ws| {
            ws.iter()
                .map(|w| {
                    let mut text = jstr(w, "warning");
                    if text.is_empty() {
                        text = jstr(w, "message");
                    }
                    let recipients: Vec<String> = w["recipients"]
                        .as_array()
                        .map(|rs| {
                            rs.iter()
                                .map(|r| {
                                    let reasons: Vec<&str> = r["reasons"]
                                        .as_array()
                                        .map(|a| a.iter().filter_map(Value::as_str).collect())
                                        .unwrap_or_default();
                                    format!("{} ({})", jstr(r, "email"), reasons.join(", "))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    format!("{}: {text} {}", jstr(w, "type"), recipients.join("; "))
                        .trim_end()
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn report(ctx: &Ctx, resp: &ApiResponse) -> Result<()> {
    let message_id = resp
        .header("x-message-id")
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let paused = resp
        .header("x-send-paused")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let warns = warnings(&resp.body);
    let all_suppressed = resp.body["warnings"]
        .as_array()
        .is_some_and(|ws| ws.iter().any(|w| jstr(w, "type") == "ALL_SUPPRESSED"));

    if ctx.json {
        let mut out = json!({ "status": if all_suppressed { "not_sent" } else { "sent" } });
        if let Some(id) = &message_id {
            out["message_id"] = json!(id);
        }
        if paused {
            out["send_paused"] = json!(true);
        }
        if let Some(w) = resp.body.get("warnings") {
            out["warnings"] = w.clone();
        }
        output::json(&out)?;
    } else {
        if !all_suppressed {
            match &message_id {
                Some(id) => {
                    output::success(&format!("Email queued successfully. Message ID: {id}"))
                }
                None => output::success("Email queued successfully."),
            }
        }
        print_notices(paused, &warns);
    }
    // Exit non-zero so scripts notice nothing was sent.
    if all_suppressed {
        bail!("email not sent: all recipients are suppressed");
    }
    Ok(())
}

fn print_notices(paused: bool, warns: &[String]) {
    if paused {
        output::warn("Sending is paused for this domain or account. The email is queued and goes out once sending resumes.");
    }
    for w in warns {
        output::warn(w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Mock;

    fn args() -> SendArgs {
        SendArgs {
            from: "sender@example.com".into(),
            to: vec!["recipient@example.com".into()],
            subject: "Hello".into(),
            text: "body".into(),
            ..SendArgs::default()
        }
    }

    fn tmp(name: &str, content: &[u8]) -> String {
        let path = std::env::temp_dir().join(format!("ms-cli-{}-{name}", std::process::id()));
        std::fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn addresses_take_names_and_respect_limits() {
        assert_eq!(
            parse_address("John Doe <john@x.com>"),
            ("john@x.com".into(), "John Doe".into())
        );
        assert_eq!(
            parse_address("\"Doe, J\" <j@x.com>"),
            ("j@x.com".into(), "Doe, J".into())
        );
        assert_eq!(
            parse_address(" a@x.com "),
            ("a@x.com".into(), String::new())
        );

        assert_eq!(
            addresses(&[r#""Doe, J" <j@x.com>,b@x.com"#.to_string()], "to", MAX_TO).unwrap(),
            vec![
                json!({"email": "j@x.com", "name": "Doe, J"}),
                json!({"email": "b@x.com"})
            ]
        );
        assert_eq!(
            split_addresses("a@x.com, B <b@x.com>"),
            vec!["a@x.com", " B <b@x.com>"]
        );

        let eleven: Vec<String> = (0..11).map(|i| format!("c{i}@x.com")).collect();
        assert!(addresses(&eleven, "cc", MAX_CC).is_err());
        let fifty: Vec<String> = (0..50).map(|i| format!("t{i}@x.com")).collect();
        assert_eq!(addresses(&fifty, "to", MAX_TO).unwrap().len(), 50);
    }

    #[test]
    fn body_has_recipients_names_and_tracking_off() {
        let body = build_body(SendArgs {
            to: vec!["A <a@x.com>".into(), "b@x.com".into()],
            cc: vec!["Carol <c@x.com>".into()],
            bcc: vec!["d@x.com".into()],
            reply_to: "r@x.com".into(),
            reply_to_name: "Support".into(),
            track_opens: Some(false),
            track_clicks: Some(true),
            precedence_bulk: Some(false),
            ..args()
        })
        .unwrap();

        assert_eq!(
            body["to"],
            json!([{"email": "a@x.com", "name": "A"}, {"email": "b@x.com"}])
        );
        assert_eq!(body["cc"], json!([{"email": "c@x.com", "name": "Carol"}]));
        assert_eq!(body["bcc"], json!([{"email": "d@x.com"}]));
        assert_eq!(
            body["reply_to"],
            json!({"email": "r@x.com", "name": "Support"})
        );
        assert_eq!(
            body["settings"],
            json!({"track_opens": false, "track_clicks": true})
        );
        assert_eq!(body["precedence_bulk"], false);
    }

    #[test]
    fn single_to_gets_to_name() {
        let body = build_body(SendArgs {
            to_name: "Recipient".into(),
            ..args()
        })
        .unwrap();
        assert_eq!(
            body["to"],
            json!([{"email": "recipient@example.com", "name": "Recipient"}])
        );
    }

    #[test]
    fn send_at_accepts_unix_and_iso() {
        assert_eq!(parse_send_at("1767225600").unwrap(), 1767225600);
        assert_eq!(parse_send_at("2026-01-01T00:00:00Z").unwrap(), 1767225600);
        assert_eq!(
            parse_send_at("2026-01-01T02:00:00+02:00").unwrap(),
            1767225600
        );
        assert!(parse_send_at("tomorrow").is_err());
    }

    #[test]
    fn body_has_attachments_inline_headers_and_vars() {
        let file = tmp("report.pdf", b"hello");
        let logo = tmp("logo.png", b"\x89PNG");
        let body = build_body(SendArgs {
            to: vec!["a@x.com".into(), "b@x.com".into()],
            attach: vec![file.clone()],
            inline: vec![format!("logo={logo}")],
            header: vec!["X-Order-Id: 8f2c14".into()],
            var: vec!["name=John".into(), "plan=Pro".into()],
            references: vec!["<a@x>".into(), "<b@x>".into()],
            language: "de".into(),
            ..args()
        })
        .unwrap();
        std::fs::remove_file(&file).ok();
        std::fs::remove_file(&logo).ok();

        let att = &body["attachments"];
        assert_eq!(att[0]["content"], "aGVsbG8=");
        assert_eq!(att[0]["disposition"], "attachment");
        assert!(att[0]["filename"].as_str().unwrap().ends_with("report.pdf"));
        assert_eq!(att[1]["disposition"], "inline");
        assert_eq!(att[1]["id"], "logo");
        assert_eq!(
            body["headers"],
            json!([{"name": "X-Order-Id", "value": "8f2c14"}])
        );
        assert_eq!(
            body["personalization"],
            json!([
                {"email": "a@x.com", "data": {"name": "John", "plan": "Pro"}},
                {"email": "b@x.com", "data": {"name": "John", "plan": "Pro"}}
            ])
        );
        assert_eq!(body["references"], json!(["<a@x>", "<b@x>"]));
        assert_eq!(body["language"], "de");
    }

    #[test]
    fn bad_pairs_fail_clearly() {
        let err = build_body(SendArgs {
            header: vec!["no colon".into()],
            ..args()
        })
        .unwrap_err();
        assert!(err.to_string().contains("--header"), "got {err}");

        let err = build_body(SendArgs {
            var: vec!["a.b=1".into()],
            ..args()
        })
        .unwrap_err();
        assert!(err.to_string().contains("dot"), "got {err}");
    }

    #[test]
    fn json_file_is_sent_as_is() {
        let body =
            json!({"from": {"email": "s@x.com"}, "to": [{"email": "a@x.com"}], "text": "hi"});
        let path = tmp("body.json", body.to_string().as_bytes());
        let mock = Mock::fixed(json!(null));

        let ctx = crate::testutil::ctx(true);
        send(
            &ctx,
            &mock.client,
            SendArgs {
                json_file: Some(path.clone()),
                ..SendArgs::default()
            },
        )
        .unwrap();
        std::fs::remove_file(&path).ok();

        let reqs = mock.finish();
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].path(), "/email");
        assert_eq!(reqs[0].json(), body);
    }

    #[test]
    fn warnings_read_both_suppression_shapes() {
        let body = json!({
            "warnings": [
                {"type": "SOME_SUPPRESSED", "warning": "Some of the recipients have been suppressed.",
                 "recipients": [{"email": "s@x.com", "reasons": ["blocklisted"]}]},
                {"type": "ALL_SUPPRESSED", "message": "All of the recipients provided have been suppressed.",
                 "recipients": [{"email": "t@x.com", "reasons": ["hard_bounced", "unsubscribed"]}]}
            ]
        });
        assert_eq!(
            warnings(&body),
            vec![
                "SOME_SUPPRESSED: Some of the recipients have been suppressed. s@x.com (blocklisted)",
                "ALL_SUPPRESSED: All of the recipients provided have been suppressed. t@x.com (hard_bounced, unsubscribed)",
            ]
        );
        assert!(warnings(&json!(null)).is_empty());
    }

    #[test]
    fn clap_accepts_tracking_false_and_rejects_json_file_with_fields() {
        use clap::Parser;
        #[derive(Parser)]
        struct T {
            #[command(flatten)]
            a: SendArgs,
        }
        let t = T::try_parse_from([
            "send",
            "--to",
            "a@x.com,\"Doe, B\" <b@x.com>",
            "--to",
            "c@x.com",
            "--track-opens=false",
            "--track-clicks",
        ])
        .unwrap();
        assert_eq!(t.a.track_opens, Some(false));
        assert_eq!(t.a.track_clicks, Some(true));
        let to = addresses(&t.a.to, "to", MAX_TO).unwrap();
        assert_eq!(to.len(), 3);
        assert_eq!(to[1], json!({"email": "b@x.com", "name": "Doe, B"}));

        assert!(T::try_parse_from(["send", "--json-file", "b.json", "--to", "a@x.com"]).is_err());
        assert!(T::try_parse_from(["send", "--json-file", "b.json"]).is_ok());
    }

    #[test]
    fn all_suppressed_fails_the_command() {
        let path = tmp("all.json", br#"{"to":[{"email":"x@y.com"}],"text":"hi"}"#);
        let mock = Mock::fixed(json!({
            "warnings": [{"type": "ALL_SUPPRESSED", "message": "All suppressed.", "recipients": []}]
        }));

        let err = send(
            &crate::testutil::ctx(true),
            &mock.client,
            SendArgs {
                json_file: Some(path.clone()),
                ..SendArgs::default()
            },
        )
        .unwrap_err();
        std::fs::remove_file(&path).ok();
        mock.finish();
        assert!(
            err.to_string().contains("all recipients are suppressed"),
            "got {err}"
        );
    }
}
