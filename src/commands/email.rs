use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::Value;

use crate::api::{self, Client};
use crate::cli::Ctx;
use crate::commands::email_send;
use crate::output;
use crate::prompt;
use crate::util::{default_date_range, jstr, resolve_domain_id};

#[derive(Args)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

// Clap argument enum, built once per run.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Sub {
    /// Send an email
    Send(Box<email_send::SendArgs>),
    /// List emails sent from a domain
    #[command(
        long_about = "List the emails sent from a domain, newest first. One row per \
recipient. Without dates the last 7 days are listed. The API serves at most 100 pages, \
so for long histories narrow the date range."
    )]
    List {
        /// domain name or ID (required)
        #[arg(long, default_value = "")]
        domain: String,
        /// start date as YYYY-MM-DD or unix timestamp (default: 7 days ago)
        #[arg(long, default_value = "")]
        date_from: String,
        /// end date as YYYY-MM-DD or unix timestamp (default: now)
        #[arg(long, default_value = "")]
        date_to: String,
        /// maximum number of emails to return (0 = up to 10000)
        #[arg(long, default_value_t = 25)]
        limit: u64,
        /// filter by status, comma-separated (queued, sent, rejected, delivered)
        #[arg(long, value_delimiter = ',')]
        status: Vec<String>,
        /// filter by interaction, comma-separated (opened, clicked, unsubscribed, complained, no_interaction)
        #[arg(long, value_delimiter = ',')]
        interaction: Vec<String>,
        /// filter by recipient email (exact match)
        #[arg(long, default_value = "")]
        recipient: String,
        /// filter by subject (partial match, min 3 chars)
        #[arg(long, default_value = "")]
        subject: String,
        /// filter by tag
        #[arg(long, default_value = "")]
        tag: String,
        /// filter by template ID
        #[arg(long, default_value = "")]
        template_id: String,
        /// filter by message ID
        #[arg(long, default_value = "")]
        message_id: String,
    },
    /// Get an email with its content and activity
    #[command(arg_required_else_help = true)]
    Get {
        /// email ID
        email_id: String,
    },
}

/// Filters for `email list`, as given on the command line.
#[derive(Default)]
struct ListFilter {
    status: Vec<String>,
    interaction: Vec<String>,
    recipient: String,
    subject: String,
    tag: String,
    template_id: String,
    message_id: String,
}

impl ListFilter {
    fn push_query(&self, query: &mut Vec<(&'static str, String)>) {
        for s in self.status.iter().filter(|s| !s.is_empty()) {
            query.push(("status[]", s.clone()));
        }
        for i in self.interaction.iter().filter(|s| !s.is_empty()) {
            query.push(("interaction[]", i.clone()));
        }
        for (key, value) in [
            ("recipient_email", &self.recipient),
            ("subject", &self.subject),
            ("tag", &self.tag),
            ("template_id", &self.template_id),
            ("message_id", &self.message_id),
        ] {
            if !value.is_empty() {
                query.push((key, value.clone()));
            }
        }
    }
}

// /emails serves pages 1 to 100 only; 100 pages of 100 rows.
const MAX_EMAILS: u64 = 10_000;

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    let client = ctx.client()?;
    match cmd.command {
        Sub::Send(args) => email_send::send(ctx, &client, *args),
        Sub::List {
            domain,
            date_from,
            date_to,
            limit,
            status,
            interaction,
            recipient,
            subject,
            tag,
            template_id,
            message_id,
        } => {
            let domain = prompt::require_arg(&domain, "domain", "Domain name or ID")?;
            let (from, to) = default_date_range(&date_from, &date_to)?;
            let filter = ListFilter {
                status,
                interaction,
                recipient,
                subject,
                tag,
                template_id,
                message_id,
            };
            let items = fetch_emails(&client, &domain, from, to, limit, &filter)?;
            list(ctx, &items)
        }
        Sub::Get { email_id } => get(ctx, &client, &email_id),
    }
}

fn fetch_emails(
    client: &Client,
    domain: &str,
    date_from: i64,
    date_to: i64,
    limit: u64,
    filter: &ListFilter,
) -> Result<Vec<Value>> {
    let domain_id = resolve_domain_id(client, domain)?;
    let mut query: Vec<(&str, String)> = vec![
        ("domain_id", domain_id),
        ("date_from", date_from.to_string()),
        ("date_to", date_to.to_string()),
    ];
    filter.push_query(&mut query);
    let limit = if limit == 0 || limit > MAX_EMAILS {
        MAX_EMAILS
    } else {
        limit
    };
    api::fetch_all_paged(client, "/emails", &query, limit)
}

fn list(ctx: &Ctx, items: &[Value]) -> Result<()> {
    if ctx.json {
        return output::json(&items);
    }

    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|e| {
            vec![
                jstr(e, "id"),
                jstr(e, "to"),
                output::truncate(&jstr(e, "subject"), 40),
                status_label(e),
                join(&e["interaction"]),
                jstr(e, "created_at"),
            ]
        })
        .collect();
    output::table(
        &["ID", "TO", "SUBJECT", "STATUS", "INTERACTION", "CREATED AT"],
        &rows,
    );
    Ok(())
}

/// A rejected email shows why it was suppressed.
fn status_label(e: &Value) -> String {
    let status = jstr(e, "status");
    let reason = jstr(e, "suppression_reason");
    if reason.is_empty() {
        status
    } else {
        format!("{status} ({reason})")
    }
}

fn join(v: &Value) -> String {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn get(ctx: &Ctx, client: &Client, email_id: &str) -> Result<()> {
    let body = client.get(&format!("/email/{email_id}"))?;

    if ctx.json {
        return output::json(&body);
    }

    let d = &body["data"];
    let rows = vec![
        vec!["ID".to_string(), jstr(d, "id")],
        vec!["From".to_string(), jstr(d, "from")],
        vec!["To".to_string(), jstr(d, "to")],
        vec!["Subject".to_string(), jstr(d, "subject")],
        vec!["Status".to_string(), status_label(d)],
        vec!["Interaction".to_string(), join(&d["interaction"])],
        vec!["Tags".to_string(), join(&d["tags"])],
        vec!["Template ID".to_string(), jstr(d, "template_id")],
        vec!["Message ID".to_string(), jstr(d, "message_id")],
        vec!["Domain ID".to_string(), jstr(d, "domain_id")],
        vec!["Created At".to_string(), jstr(d, "created_at")],
    ];
    output::table(&["FIELD", "VALUE"], &rows);

    let text = jstr(d, "text");
    let html = jstr(d, "html");
    println!();
    if text.is_empty() && html.is_empty() {
        println!("Content: not stored (content tracking is off for this domain)");
    } else if !text.is_empty() {
        println!("Text:\n{text}");
    } else {
        println!("HTML:\n{html}");
    }

    let activity: Vec<Vec<String>> = d["activity"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|ev| {
                    let mut kind = jstr(ev, "type");
                    let reason = jstr(ev, "suppression_reason");
                    if !reason.is_empty() {
                        kind = format!("{kind} ({reason})");
                    }
                    vec![jstr(ev, "created_at"), kind]
                })
                .collect()
        })
        .unwrap_or_default();
    println!();
    output::table(&["TIME", "EVENT"], &activity);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn list_sends_required_params_and_array_filters() {
        let mock = crate::testutil::Mock::fixed(crate::testutil::empty_page());
        let filter = ListFilter {
            status: vec!["sent".into(), "delivered".into()],
            interaction: vec!["opened".into()],
            recipient: "a@x.com".into(),
            tag: "receipt".into(),
            ..ListFilter::default()
        };

        fetch_emails(&mock.client, "dom-1", 100, 200, 25, &filter).unwrap();

        let reqs = mock.finish();
        let r = &reqs[0];
        assert_eq!(r.path(), "/emails");
        assert_eq!(r.query_values("domain_id"), vec!["dom-1"]);
        assert_eq!(r.query_values("date_from"), vec!["100"]);
        assert_eq!(r.query_values("date_to"), vec!["200"]);
        assert_eq!(r.query_values("status[]"), vec!["sent", "delivered"]);
        assert_eq!(r.query_values("interaction[]"), vec!["opened"]);
        assert_eq!(r.query_values("recipient_email"), vec!["a@x.com"]);
        assert_eq!(r.query_values("tag"), vec!["receipt"]);
        assert!(r.query_values("subject").is_empty());
        assert!(
            r.query_values("status").is_empty(),
            "status must be an array"
        );
    }

    #[test]
    fn status_label_shows_suppression_reason() {
        let e = json!({"status": "rejected", "suppression_reason": "hard_bounced"});
        assert_eq!(status_label(&e), "rejected (hard_bounced)");
        let e = json!({"status": "delivered", "suppression_reason": null});
        assert_eq!(status_label(&e), "delivered");
    }
}
