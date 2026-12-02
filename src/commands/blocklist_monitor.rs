use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::api::{self, Client};
use crate::cli::Ctx;
use crate::output;
use crate::prompt;
use crate::util::jstr;

#[derive(Args)]
#[command(long_about = "Watch sending domains, IPs and IP ranges (CIDR) for blocklist hits.")]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// List blocklist monitors
    List {
        /// maximum number of monitors to return (0 = all)
        #[arg(long, default_value_t = 0)]
        limit: u64,
        /// search by name or address
        #[arg(long, default_value = "")]
        query: String,
        /// sort by name, address, created_at, updated_at or blocklisted
        #[arg(long, default_value = "")]
        sort_by: String,
        /// sort order (asc or desc)
        #[arg(long, default_value = "")]
        order: String,
    },
    /// Get a monitor with its current hits, or the IPs of a range
    #[command(arg_required_else_help = true)]
    Get {
        /// monitor ID
        id: String,
    },
    /// Create a monitor for a domain, an IP or a CIDR range
    Create {
        /// verified sending domain, IP, or CIDR block like 192.0.2.0/24 (required)
        #[arg(long, default_value = "")]
        address: String,
        /// display name (default: the address)
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        notify: Notify,
    },
    /// Update a monitor's name or notifications
    #[command(arg_required_else_help = true)]
    Update {
        /// monitor ID
        id: String,
        /// display name
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        notify: Notify,
    },
    /// Delete a monitor (a range deletes all its IPs)
    #[command(arg_required_else_help = true)]
    Delete {
        /// monitor ID
        id: String,
    },
}

#[derive(Args, Default)]
struct Notify {
    /// send notifications on blocklist hits (--notify=false to stop)
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    notify: Option<bool>,
    /// email address to notify (turns notifications on)
    #[arg(long)]
    notify_email: Option<String>,
    /// webhook URL to notify (turns notifications on)
    #[arg(long)]
    notify_url: Option<String>,
}

impl Notify {
    fn apply(self, body: &mut Value) -> Result<()> {
        let has_target = self.notify_email.is_some() || self.notify_url.is_some();
        let notify = match self.notify {
            Some(false) if has_target => {
                bail!("--notify=false cannot be combined with --notify-email or --notify-url")
            }
            Some(v) => Some(v),
            None if has_target => Some(true),
            None => None,
        };
        if notify == Some(true) && !has_target && body.get("address").is_some() {
            bail!("--notify needs --notify-email or --notify-url");
        }
        if let Some(v) = notify {
            body["notify"] = json!(v);
        }
        if let Some(v) = self.notify_email {
            body["notify_email"] = json!(v);
        }
        if let Some(v) = self.notify_url {
            body["notify_address"] = json!(v);
        }
        Ok(())
    }
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    let client = ctx.client()?;
    match cmd.command {
        Sub::List {
            limit,
            query,
            sort_by,
            order,
        } => list(ctx, &client, limit, &query, &sort_by, &order),
        Sub::Get { id } => get(ctx, &client, &id),
        Sub::Create {
            address,
            name,
            notify,
        } => {
            let address = prompt::require_arg(&address, "address", "Domain, IP or CIDR")?;
            let result = create(&client, &address, name, notify)?;
            saved(ctx, &result, "created")
        }
        Sub::Update { id, name, notify } => {
            let result = update(&client, &id, name, notify)?;
            saved(ctx, &result, "updated")
        }
        Sub::Delete { id } => {
            client.delete(&format!("/blocklist-monitoring/{id}"))?;
            if ctx.json {
                return output::json(&json!({"status": "deleted", "id": id}));
            }
            output::success(&format!("Blocklist monitor {id} deleted."));
            Ok(())
        }
    }
}

fn create(client: &Client, address: &str, name: Option<String>, notify: Notify) -> Result<Value> {
    let mut body = json!({ "address": address });
    if let Some(v) = name {
        body["name"] = json!(v);
    }
    notify.apply(&mut body)?;
    client.post("/blocklist-monitoring", &body)
}

fn update(client: &Client, id: &str, name: Option<String>, notify: Notify) -> Result<Value> {
    let mut body = json!({});
    if let Some(v) = name {
        body["name"] = json!(v);
    }
    notify.apply(&mut body)?;
    if body.as_object().is_some_and(|o| o.is_empty()) {
        bail!("nothing to update: pass --name or a notify flag");
    }
    client.put(&format!("/blocklist-monitoring/{id}"), &body)
}

/// `blocklisted` is a count of lists, null until the first check finishes.
fn listed(m: &Value) -> String {
    if m.get("in_progress").and_then(Value::as_bool) == Some(true) {
        return "checking".to_string();
    }
    match m.get("blocklisted").and_then(Value::as_i64) {
        Some(0) => "clean".to_string(),
        Some(n) => format!("listed on {n}"),
        None => String::new(),
    }
}

fn list(
    ctx: &Ctx,
    client: &Client,
    limit: u64,
    query: &str,
    sort_by: &str,
    order: &str,
) -> Result<()> {
    let mut q: Vec<(&str, String)> = Vec::new();
    for (key, value) in [("query", query), ("sort_by", sort_by), ("order", order)] {
        if !value.is_empty() {
            q.push((key, value.to_string()));
        }
    }
    let items = api::fetch_all_paged(client, "/blocklist-monitoring", &q, limit)?;

    if ctx.json {
        return output::json(&items);
    }

    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|m| {
            vec![
                jstr(m, "id"),
                jstr(m, "name"),
                jstr(m, "address"),
                jstr(m, "type"),
                listed(m),
                jstr(m, "last_check"),
            ]
        })
        .collect();
    output::table(
        &["ID", "NAME", "ADDRESS", "TYPE", "STATUS", "LAST CHECK"],
        &rows,
    );
    Ok(())
}

fn forwards(m: &Value) -> String {
    m["forwards"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|f| format!("{} {}", jstr(f, "type"), jstr(f, "value")))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn get(ctx: &Ctx, client: &Client, id: &str) -> Result<()> {
    let body = client.get(&format!("/blocklist-monitoring/{id}"))?;

    if ctx.json {
        return output::json(&body);
    }

    let d = &body["data"];
    let rows = vec![
        vec!["ID".to_string(), jstr(d, "id")],
        vec!["Name".to_string(), jstr(d, "name")],
        vec!["Address".to_string(), jstr(d, "address")],
        vec!["Type".to_string(), jstr(d, "type")],
        vec!["Status".to_string(), listed(d)],
        vec!["Lists Checked".to_string(), jstr(d, "last_checks_count")],
        vec!["Last Check".to_string(), jstr(d, "last_check")],
        vec!["Next Check".to_string(), jstr(d, "next_check")],
        vec!["Notify".to_string(), forwards(d)],
    ];
    output::table(&["FIELD", "VALUE"], &rows);
    println!();

    if let Some(children) = d["children"].as_array() {
        let rows: Vec<Vec<String>> = children
            .iter()
            .map(|c| vec![jstr(c, "id"), jstr(c, "address"), listed(c)])
            .collect();
        output::table(&["ID", "IP", "STATUS"], &rows);
    } else {
        let rows: Vec<Vec<String>> = d["hits"]
            .as_array()
            .map(|hits| {
                hits.iter()
                    .map(|h| {
                        vec![
                            jstr(h, "blocklist_host"),
                            jstr(h, "listed_at"),
                            jstr(h, "delisted_at"),
                        ]
                    })
                    .collect()
            })
            .unwrap_or_default();
        output::table(&["BLOCKLIST", "LISTED AT", "DELISTED AT"], &rows);
    }
    Ok(())
}

fn saved(ctx: &Ctx, result: &Value, verb: &str) -> Result<()> {
    if ctx.json {
        return output::json(result);
    }
    let d = &result["data"];
    output::success(&format!(
        "Blocklist monitor {verb}: {} ({}), ID {}.",
        jstr(d, "name"),
        jstr(d, "address"),
        jstr(d, "id")
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Mock;

    #[test]
    fn create_with_email_turns_notify_on() {
        let mock = Mock::fixed(json!({"data": {"id": "bm-1"}}));

        create(
            &mock.client,
            "example.com",
            Some("My Domain".into()),
            Notify {
                notify_email: Some("admin@example.com".into()),
                ..Notify::default()
            },
        )
        .unwrap();

        let reqs = mock.finish();
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].path(), "/blocklist-monitoring");
        assert_eq!(
            reqs[0].json(),
            json!({
                "address": "example.com",
                "name": "My Domain",
                "notify": true,
                "notify_email": "admin@example.com"
            })
        );
    }

    #[test]
    fn create_notify_without_target_fails() {
        let mock = Mock::fixed(json!({}));
        let err = create(
            &mock.client,
            "192.0.2.0/30",
            None,
            Notify {
                notify: Some(true),
                ..Notify::default()
            },
        );
        assert!(err.is_err());
        assert!(mock.finish().is_empty());
    }

    #[test]
    fn update_can_turn_notify_off() {
        let mock = Mock::fixed(json!({"data": {"id": "bm-1"}}));

        update(
            &mock.client,
            "bm-1",
            None,
            Notify {
                notify: Some(false),
                ..Notify::default()
            },
        )
        .unwrap();

        let reqs = mock.finish();
        assert_eq!(reqs[0].method, "PUT");
        assert_eq!(reqs[0].path(), "/blocklist-monitoring/bm-1");
        assert_eq!(reqs[0].json(), json!({"notify": false}));
    }

    #[test]
    fn update_without_flags_fails() {
        let mock = Mock::fixed(json!({}));
        assert!(update(&mock.client, "bm-1", None, Notify::default()).is_err());
        assert!(mock.finish().is_empty());
    }

    #[test]
    fn listed_reads_counts_and_progress() {
        assert_eq!(listed(&json!({"blocklisted": 0})), "clean");
        assert_eq!(listed(&json!({"blocklisted": 2})), "listed on 2");
        assert_eq!(
            listed(&json!({"in_progress": true, "blocklisted": null})),
            "checking"
        );
    }
}
