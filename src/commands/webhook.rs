use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::api::{self, Client};
use crate::cli::Ctx;
use crate::output;
use crate::prompt;
use crate::util::{jpath, jstr, resolve_domain_id};

#[derive(Args)]
#[command(long_about = "List, view, create, update, and delete webhooks.")]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// List webhooks for a domain
    List {
        /// domain name or ID (required)
        #[arg(long, default_value = "")]
        domain: String,
        /// maximum number of webhooks to return
        #[arg(long, default_value_t = 0)]
        limit: u64,
        /// only webhooks with this payload version (1 or 2)
        #[arg(long)]
        version: Option<i64>,
    },
    /// Get webhook details
    #[command(arg_required_else_help = true)]
    Get {
        /// webhook ID
        webhook_id: String,
    },
    /// Create a webhook
    #[command(
        long_about = "Create a new webhook.\n\nValid events: activity.sent, activity.delivered, activity.soft_bounced, activity.hard_bounced, activity.deferred, activity.opened, activity.opened_unique, activity.clicked, activity.clicked_unique, activity.unsubscribed, activity.spam_complaint, activity.suppressed, activity.survey_opened, activity.survey_submitted, sender_identity.verified, maintenance.start, maintenance.end, inbound_forward.failed, inbound_message.rejected, email_single.verified, email_list.created, email_list.verified, bulk_email.completed, recipient.on_hold_added, recipient.on_hold_removed, domain.reputation_changed, account.reputation_changed"
    )]
    Create {
        /// webhook name (required)
        #[arg(long, default_value = "")]
        name: String,
        /// webhook URL (required)
        #[arg(long, default_value = "")]
        url: String,
        /// domain name or ID (required)
        #[arg(long, default_value = "")]
        domain: String,
        /// webhook events (required)
        #[arg(long, value_delimiter = ',')]
        events: Option<Vec<String>>,
        /// whether the webhook is enabled (--enabled=false creates it disabled)
        #[arg(
            long,
            default_value_t = true,
            action = clap::ArgAction::Set,
            num_args = 0..=1,
            default_missing_value = "true"
        )]
        enabled: bool,
        /// let the webhook be changed in the app
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        editable: Option<bool>,
    },
    /// Update an existing webhook
    #[command(
        arg_required_else_help = true,
        long_about = "Update an existing webhook.\n\nValid events: activity.sent, activity.delivered, activity.soft_bounced, activity.hard_bounced, activity.deferred, activity.opened, activity.opened_unique, activity.clicked, activity.clicked_unique, activity.unsubscribed, activity.spam_complaint, activity.suppressed, activity.survey_opened, activity.survey_submitted, sender_identity.verified, maintenance.start, maintenance.end, inbound_forward.failed, inbound_message.rejected, email_single.verified, email_list.created, email_list.verified, bulk_email.completed, recipient.on_hold_added, recipient.on_hold_removed, domain.reputation_changed, account.reputation_changed"
    )]
    Update {
        /// webhook ID
        webhook_id: String,
        /// webhook name
        #[arg(long)]
        name: Option<String>,
        /// webhook URL
        #[arg(long)]
        url: Option<String>,
        /// webhook events
        #[arg(long, value_delimiter = ',')]
        events: Option<Vec<String>>,
        /// whether the webhook is enabled
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        enabled: Option<bool>,
        /// payload version; only 2, a webhook can't go back to version 1
        #[arg(long, value_parser = clap::value_parser!(i64).range(2..=2))]
        version: Option<i64>,
    },
    /// Delete a webhook
    #[command(arg_required_else_help = true)]
    Delete {
        /// webhook ID
        webhook_id: String,
    },
    /// Move version 1 webhooks to version 2
    #[command(
        long_about = "Move webhooks to payload version 2. Version 1 stopped working \
on December 1, 2026. Version 2 changes the payload format, so update the receiving \
endpoint first. A webhook can't go back to version 1.\n\n\
Pass webhook IDs, or --all to find version 1 webhooks on every domain. With --dry-run \
the version 1 webhooks are only listed."
    )]
    Upgrade {
        /// webhook IDs to upgrade
        #[arg(required_unless_present = "all")]
        webhook_ids: Vec<String>,
        /// find and upgrade every version 1 webhook on every domain
        #[arg(long, conflicts_with = "webhook_ids")]
        all: bool,
        /// only list what would be upgraded
        #[arg(long)]
        dry_run: bool,
    },
}

fn yes_no(b: bool) -> String {
    if b { "Yes" } else { "No" }.to_string()
}

fn fmt_rfc3339(s: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
        .unwrap_or_else(|_| s.to_string())
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    let client = ctx.client()?;
    match cmd.command {
        Sub::List {
            domain,
            limit,
            version,
        } => list(ctx, &client, &domain, limit, version),
        Sub::Get { webhook_id } => get(ctx, &client, &webhook_id),
        Sub::Create {
            name,
            url,
            domain,
            events,
            enabled,
            editable,
        } => create(
            ctx, &client, &name, &url, &domain, events, enabled, editable,
        ),
        Sub::Update {
            webhook_id,
            name,
            url,
            events,
            enabled,
            version,
        } => update(
            ctx,
            &client,
            &webhook_id,
            WebhookUpdate {
                name,
                url,
                events,
                enabled,
                version,
            },
        ),
        Sub::Delete { webhook_id } => delete(ctx, &client, &webhook_id),
        Sub::Upgrade {
            webhook_ids,
            all,
            dry_run,
        } => upgrade(ctx, &client, webhook_ids, all, dry_run),
    }
}

fn list(ctx: &Ctx, client: &Client, domain: &str, limit: u64, version: Option<i64>) -> Result<()> {
    let domain = prompt::require_arg(domain, "domain", "Domain name or ID")?;
    let domain_id = resolve_domain_id(client, &domain)?;

    let data = match version {
        // The filter is local, so every page is read before it and --limit after it.
        Some(v) => {
            let mut items =
                api::fetch_all_paged(client, "/webhooks", &[("domain_id", domain_id)], 0)?;
            items.retain(|w| w.get("version").and_then(Value::as_i64) == Some(v));
            if limit > 0 {
                items.truncate(limit as usize);
            }
            Value::Array(items)
        }
        None => {
            let mut query = vec![("domain_id", domain_id)];
            if limit > 0 {
                query.push(("limit", limit.to_string()));
            }
            list_data(&client.get_with("/webhooks", &query)?)
        }
    };

    if ctx.json {
        return output::json(&data);
    }

    let rows: Vec<Vec<String>> = data
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|w| {
                    vec![
                        jstr(w, "id"),
                        output::truncate(&jstr(w, "name"), 40),
                        output::truncate(&jstr(w, "url"), 50),
                        jstr(w, "version"),
                        yes_no(w.get("enabled").and_then(Value::as_bool).unwrap_or(false)),
                        fmt_rfc3339(&jstr(w, "created_at")),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();

    output::table(
        &["ID", "NAME", "URL", "VERSION", "ENABLED", "CREATED AT"],
        &rows,
    );
    Ok(())
}
fn list_data(body: &Value) -> Value {
    body.get("data").cloned().unwrap_or_else(|| json!([]))
}

fn get(ctx: &Ctx, client: &Client, webhook_id: &str) -> Result<()> {
    let body = client.get(&format!("/webhooks/{webhook_id}"))?;

    if ctx.json {
        return output::json(&body);
    }

    let d = body.get("data").cloned().unwrap_or(Value::Null);
    let enabled = yes_no(d.get("enabled").and_then(Value::as_bool).unwrap_or(false));

    println!("ID:           {}", jstr(&d, "id"));
    println!("Name:         {}", jstr(&d, "name"));
    println!("URL:          {}", jstr(&d, "url"));
    println!("Version:      {}", jstr(&d, "version"));
    println!("Enabled:      {enabled}");
    println!("Created At:   {}", fmt_rfc3339(&jstr(&d, "created_at")));
    println!("Updated At:   {}", fmt_rfc3339(&jstr(&d, "updated_at")));

    println!();
    println!("Events:");
    if let Some(Value::Array(events)) = d.get("events") {
        for e in events {
            if let Value::String(s) = e {
                println!("  - {s}");
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn create(
    ctx: &Ctx,
    client: &Client,
    name: &str,
    url: &str,
    domain: &str,
    events: Option<Vec<String>>,
    enabled: bool,
    editable: Option<bool>,
) -> Result<()> {
    let name = prompt::require_arg(name, "name", "Webhook name")?;
    let url = prompt::require_arg(url, "url", "Webhook URL")?;
    let domain = prompt::require_arg(domain, "domain", "Domain name or ID")?;
    let domain_id = resolve_domain_id(client, &domain)?;
    let events =
        prompt::require_slice_arg(&events.unwrap_or_default(), "events", "Webhook events")?;

    // The API still defaults to version 1, which stopped working on
    // December 1, 2026, so version 2 is always sent.
    let mut body = json!({
        "name": name,
        "domain_id": domain_id,
        "url": url,
        "enabled": enabled,
        "events": events,
        "version": 2,
    });
    if let Some(v) = editable {
        body["editable"] = json!(v);
    }

    let result = client.post("/webhooks", &body)?;

    if ctx.json {
        return output::json(&result);
    }

    output::success(&format!(
        "Webhook created successfully. ID: {}",
        jstr(&result["data"], "id")
    ));
    Ok(())
}

struct WebhookUpdate {
    name: Option<String>,
    url: Option<String>,
    events: Option<Vec<String>>,
    enabled: Option<bool>,
    version: Option<i64>,
}

fn update(ctx: &Ctx, client: &Client, webhook_id: &str, update: WebhookUpdate) -> Result<()> {
    let WebhookUpdate {
        name,
        url,
        events,
        enabled,
        version,
    } = update;
    let mut body = json!({});

    if let Some(v) = name {
        body["name"] = json!(v);
    }
    if let Some(v) = url {
        body["url"] = json!(v);
    }
    if let Some(v) = events {
        body["events"] = json!(v);
    }
    if let Some(v) = enabled {
        body["enabled"] = json!(v);
    }
    if let Some(v) = version {
        body["version"] = json!(v);
    }

    let result = client.put(&format!("/webhooks/{webhook_id}"), &body)?;

    if ctx.json {
        return output::json(&result);
    }

    output::success(&format!("Webhook {webhook_id} updated successfully."));
    Ok(())
}

fn delete(_ctx: &Ctx, client: &Client, webhook_id: &str) -> Result<()> {
    client.delete(&format!("/webhooks/{webhook_id}"))?;
    output::success(&format!("Webhook {webhook_id} deleted successfully."));
    Ok(())
}

/// Every version 1 webhook on every domain.
fn find_v1(client: &Client) -> Result<Vec<Value>> {
    let domains = api::fetch_all_paged(client, "/domains", &[], 0)?;
    let mut found = Vec::new();
    for d in &domains {
        let hooks = api::fetch_all_paged(client, "/webhooks", &[("domain_id", jstr(d, "id"))], 0)?;
        found.extend(
            hooks
                .into_iter()
                .filter(|w| w.get("version").and_then(Value::as_i64) == Some(1)),
        );
    }
    Ok(found)
}

fn upgrade(ctx: &Ctx, client: &Client, ids: Vec<String>, all: bool, dry_run: bool) -> Result<()> {
    let targets: Vec<Value> = if all {
        find_v1(client)?
    } else {
        ids.into_iter().map(|id| json!({ "id": id })).collect()
    };

    if dry_run || targets.is_empty() {
        if ctx.json {
            return output::json(&targets);
        }
        if targets.is_empty() {
            output::success("No version 1 webhooks found.");
            return Ok(());
        }
        let rows: Vec<Vec<String>> = targets
            .iter()
            .map(|w| {
                vec![
                    jstr(w, "id"),
                    jpath(w, "domain.name"),
                    jstr(w, "name"),
                    jstr(w, "url"),
                ]
            })
            .collect();
        output::table(&["ID", "DOMAIN", "NAME", "URL"], &rows);
        return Ok(());
    }

    if all
        && prompt::is_interactive()
        && !prompt::confirm(&format!(
            "Upgrade {} webhook(s) to version 2? Their payload format changes.",
            targets.len()
        ))?
    {
        return Ok(());
    }

    // An upgrade can't be undone, so a failure must not hide the ones that
    // already went through: keep going and report both lists.
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for w in &targets {
        let id = jstr(w, "id");
        match client.put(&format!("/webhooks/{id}"), &json!({ "version": 2 })) {
            Ok(_) => {
                if !ctx.json {
                    output::success(&format!("Webhook {id} upgraded to version 2."));
                }
                done.push(id);
            }
            Err(e) => {
                if !ctx.json {
                    output::error(&format!("Webhook {id} not upgraded: {e}"));
                }
                failed.push(json!({ "id": id, "error": e.to_string() }));
            }
        }
    }
    if ctx.json {
        output::json(&json!({ "upgraded": done, "failed": failed }))?;
    }
    if !failed.is_empty() {
        bail!(
            "{} of {} webhooks not upgraded",
            failed.len(),
            done.len() + failed.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ENV_LOCK;
    use std::thread::JoinHandle;

    struct Captured {
        method: String,
        url: String,
        body: String,
    }

    fn mock(response: Value) -> (Client, JoinHandle<Captured>) {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind mock server");
        let addr = format!("http://{}", server.server_addr());
        let handle = std::thread::spawn(move || {
            let mut req = server.recv().expect("receive request");
            let mut body = String::new();
            req.as_reader()
                .read_to_string(&mut body)
                .expect("read body");
            let cap = Captured {
                method: req.method().to_string(),
                url: req.url().to_string(),
                body,
            };
            let resp = tiny_http::Response::from_string(response.to_string()).with_header(
                tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                    .expect("header"),
            );
            req.respond(resp).expect("respond");
            cap
        });
        let client = {
            let _guard = ENV_LOCK.lock().unwrap();
            std::env::set_var("MAILERSEND_API_BASE_URL", &addr);
            let client = Client::new("test-token".into(), false);
            std::env::remove_var("MAILERSEND_API_BASE_URL");
            client
        };
        (client, handle)
    }

    fn test_ctx(json: bool) -> Ctx {
        Ctx {
            profile: None,
            verbose: false,
            json,
        }
    }

    fn list_response() -> Value {
        json!({
            "data": [
                {
                    "id": "wh-1",
                    "url": "https://example.com/hook",
                    "events": ["activity.sent"],
                    "name": "Test Webhook",
                    "enabled": true,
                    "editable": true,
                    "created_at": "2024-01-01T00:00:00Z",
                    "updated_at": "2024-01-01T00:00:00Z"
                }
            ],
            "links": {
                "first": "https://api.mailersend.com/v1/webhooks?page=1",
                "last": "https://api.mailersend.com/v1/webhooks?page=1",
                "prev": "",
                "next": ""
            },
            "meta": {
                "current_page": 1,
                "from": 1,
                "path": "https://api.mailersend.com/v1/webhooks",
                "per_page": 25,
                "to": 1
            }
        })
    }

    #[test]
    fn list_json_output_data_is_array() {
        let data = list_data(&list_response());
        assert!(data.is_array(), "JSON output data should be an array");
        assert_eq!(data[0]["id"], "wh-1");
    }

    // Port of TestWebhookListCmd_MockServer.
    #[test]
    fn list_hits_webhooks_endpoint_with_domain_query() {
        let (client, server) = mock(json!({
            "data": [],
            "links": {"first": "", "last": "", "prev": "", "next": ""},
            "meta": {"current_page": 1, "from": 0, "per_page": 25, "to": 0}
        }));

        list(&test_ctx(false), &client, "dom-1", 0, None).expect("list");

        let cap = server.join().expect("server thread");
        assert_eq!(cap.method, "GET");
        assert_eq!(cap.url.split('?').next().unwrap(), "/webhooks");
        assert!(
            cap.url.contains("domain_id=dom-1"),
            "expected domain_id in query string"
        );
    }

    #[test]
    fn list_passes_limit_query_when_set() {
        let (client, server) = mock(json!({
            "data": [],
            "links": {"first": "", "last": "", "prev": "", "next": ""},
            "meta": {"current_page": 1, "from": 0, "per_page": 25, "to": 0}
        }));

        list(&test_ctx(false), &client, "dom-1", 5, None).expect("list");

        let cap = server.join().expect("server thread");
        assert!(cap.url.contains("limit=5"));
    }

    #[test]
    fn create_posts_webhook_body() {
        let (client, server) = mock(json!({"data": {"id": "wh-new"}}));

        create(
            &test_ctx(false),
            &client,
            "My Hook",
            "https://example.com/hook",
            "dom-1",
            Some(vec![
                "activity.sent".to_string(),
                "activity.delivered".to_string(),
            ]),
            true,
            Some(true),
        )
        .expect("create");

        let cap = server.join().expect("server thread");
        assert_eq!(cap.method, "POST");
        assert_eq!(cap.url, "/webhooks");
        let body: Value = serde_json::from_str(&cap.body).expect("json body");
        assert_eq!(body["name"], "My Hook");
        assert_eq!(body["domain_id"], "dom-1");
        assert_eq!(body["url"], "https://example.com/hook");
        assert_eq!(body["enabled"], true);
        assert_eq!(
            body["events"],
            json!(["activity.sent", "activity.delivered"])
        );
        assert_eq!(body["version"], 2);
        assert_eq!(body["editable"], true);
    }

    #[test]
    fn update_puts_only_changed_fields() {
        let (client, server) = mock(json!({"data": {"id": "wh-1"}}));

        update(
            &test_ctx(false),
            &client,
            "wh-1",
            WebhookUpdate {
                name: Some("New Name".to_string()),
                url: None,
                events: None,
                enabled: Some(false),
                version: None,
            },
        )
        .expect("update");

        let cap = server.join().expect("server thread");
        assert_eq!(cap.method, "PUT");
        assert_eq!(cap.url, "/webhooks/wh-1");
        let body: Value = serde_json::from_str(&cap.body).expect("json body");
        assert_eq!(body["name"], "New Name");
        assert_eq!(body["enabled"], false);
        assert_eq!(body["url"], Value::Null);
        assert_eq!(body["version"], Value::Null);
    }

    #[test]
    fn delete_hits_webhooks_endpoint() {
        let (client, server) = mock(json!({}));

        delete(&test_ctx(false), &client, "wh-1").expect("delete");

        let cap = server.join().expect("server thread");
        assert_eq!(cap.method, "DELETE");
        assert_eq!(cap.url, "/webhooks/wh-1");
    }

    fn parse_create_enabled(args: &[&str]) -> bool {
        use clap::Parser;
        #[derive(Parser)]
        struct T {
            #[command(subcommand)]
            sub: Sub,
        }
        let mut argv = vec!["webhook", "create"];
        argv.extend_from_slice(args);
        match T::try_parse_from(argv).expect("parse").sub {
            Sub::Create { enabled, .. } => enabled,
            _ => unreachable!(),
        }
    }

    #[test]
    fn create_enabled_flag_accepts_false() {
        assert!(parse_create_enabled(&[]));
        assert!(parse_create_enabled(&["--enabled"]));
        assert!(parse_create_enabled(&["--enabled=true"]));
        assert!(!parse_create_enabled(&["--enabled=false"]));
        assert!(!parse_create_enabled(&["--enabled", "false"]));
    }

    #[test]
    fn upgrade_all_finds_v1_webhooks_on_every_domain() {
        let mock = crate::testutil::Mock::start(|path| {
            if path == "/domains" {
                json!({"data": [{"id": "d1"}, {"id": "d2"}], "links": {"next": null}})
            } else if path == "/webhooks" {
                json!({"data": [
                    {"id": "old", "version": 1},
                    {"id": "new", "version": 2}
                ], "links": {"next": null}})
            } else {
                json!({"data": {}})
            }
        });

        upgrade(
            &crate::testutil::ctx(true),
            &mock.client,
            vec![],
            true,
            false,
        )
        .unwrap();

        let reqs = mock.finish();
        let puts: Vec<_> = reqs.iter().filter(|r| r.method == "PUT").collect();
        assert_eq!(puts.len(), 2, "one v1 webhook per domain: {reqs:?}");
        assert!(puts.iter().all(|r| r.path() == "/webhooks/old"));
        assert_eq!(puts[0].json(), json!({"version": 2}));
    }

    #[test]
    fn upgrade_dry_run_changes_nothing() {
        let mock = crate::testutil::Mock::start(|path| {
            if path == "/domains" {
                json!({"data": [{"id": "d1"}], "links": {"next": null}})
            } else {
                json!({"data": [{"id": "old", "version": 1}], "links": {"next": null}})
            }
        });

        upgrade(
            &crate::testutil::ctx(true),
            &mock.client,
            vec![],
            true,
            true,
        )
        .unwrap();

        assert!(mock.finish().iter().all(|r| r.method == "GET"));
    }

    #[test]
    fn version_1_is_rejected_on_update() {
        use clap::Parser;
        #[derive(Parser)]
        struct T {
            #[command(subcommand)]
            sub: Sub,
        }
        assert!(T::try_parse_from(["webhook", "update", "wh-1", "--version", "1"]).is_err());
        assert!(T::try_parse_from(["webhook", "update", "wh-1", "--version", "2"]).is_ok());
        assert!(T::try_parse_from(["webhook", "create", "--version", "1"]).is_err());
    }

    #[test]
    fn list_version_filter_reads_every_page_then_limits() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mock = crate::testutil::Mock::start(move |_| {
            if c.fetch_add(1, Ordering::SeqCst) == 0 {
                json!({"data": [{"id": "a", "version": 2}, {"id": "b", "version": 1}],
                       "links": {"next": "page2"}})
            } else {
                json!({"data": [{"id": "c", "version": 1}, {"id": "d", "version": 1}],
                       "links": {"next": null}})
            }
        });

        list(
            &crate::testutil::ctx(true),
            &mock.client,
            "dom-1",
            2,
            Some(1),
        )
        .unwrap();

        let reqs = mock.finish();
        assert_eq!(reqs.len(), 2, "both pages read: {reqs:?}");
        assert_eq!(reqs[1].query_values("page"), vec!["2"]);
    }

    #[test]
    fn upgrade_keeps_going_and_reports_failures() {
        let mock = crate::testutil::Mock::scripted(|cap| {
            if cap.method == "PUT" && cap.path() == "/webhooks/bad" {
                crate::testutil::Reply::status(422, json!({"message": "invalid"}))
            } else {
                crate::testutil::Reply::json(json!({"data": {}}))
            }
        });

        let err = upgrade(
            &crate::testutil::ctx(true),
            &mock.client,
            vec!["a".into(), "bad".into(), "c".into()],
            false,
            false,
        )
        .unwrap_err();

        let puts: Vec<String> = mock
            .finish()
            .into_iter()
            .filter(|r| r.method == "PUT")
            .map(|r| r.path().to_string())
            .collect();
        assert_eq!(puts, vec!["/webhooks/a", "/webhooks/bad", "/webhooks/c"]);
        assert!(err.to_string().contains("1 of 3"), "got {err}");
    }
}
