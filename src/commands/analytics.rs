use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde_json::Value;

use crate::api::Client;
use crate::cli::Ctx;
use crate::output;
use crate::util::{default_date_range, jint, jstr, resolve_domain_id};

#[derive(Args)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Get analytics grouped by date
    Date {
        /// start date as YYYY-MM-DD or unix timestamp (required)
        #[arg(long, default_value = "")]
        date_from: String,
        /// end date as YYYY-MM-DD or unix timestamp (required)
        #[arg(long, default_value = "")]
        date_to: String,
        /// filter by domain name or ID
        #[arg(long, default_value = "")]
        domain: String,
        /// group by: days, weeks, months, years
        #[arg(long, default_value = "")]
        group_by: String,
        /// filter by tags
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        /// event types to retrieve (required, min 1): queued, sent, delivered, soft_bounced,
        /// hard_bounced, deferred, opened, opened_unique, clicked, clicked_unique, unsubscribed,
        /// spam_complaints, survey_opened, survey_submitted, suppressed
        #[arg(long, value_delimiter = ',')]
        event: Vec<String>,
    },
    /// Get analytics grouped by country
    Country {
        /// start date as YYYY-MM-DD or unix timestamp (required)
        #[arg(long, default_value = "")]
        date_from: String,
        /// end date as YYYY-MM-DD or unix timestamp (required)
        #[arg(long, default_value = "")]
        date_to: String,
        /// filter by domain name or ID
        #[arg(long, default_value = "")]
        domain: String,
        /// filter by tags
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
    },
    /// Get analytics grouped by user agent name
    UaName {
        /// start date as YYYY-MM-DD or unix timestamp (required)
        #[arg(long, default_value = "")]
        date_from: String,
        /// end date as YYYY-MM-DD or unix timestamp (required)
        #[arg(long, default_value = "")]
        date_to: String,
        /// filter by domain name or ID
        #[arg(long, default_value = "")]
        domain: String,
        /// filter by tags
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
    },
    /// Get analytics grouped by user agent type
    UaType {
        /// start date as YYYY-MM-DD or unix timestamp (required)
        #[arg(long, default_value = "")]
        date_from: String,
        /// end date as YYYY-MM-DD or unix timestamp (required)
        #[arg(long, default_value = "")]
        date_to: String,
        /// filter by domain name or ID
        #[arg(long, default_value = "")]
        domain: String,
        /// filter by tags
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
    },
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    match cmd.command {
        Sub::Date {
            date_from,
            date_to,
            domain,
            group_by,
            tags,
            event,
        } => date(ctx, &date_from, &date_to, &domain, &group_by, &tags, &event),
        Sub::Country {
            date_from,
            date_to,
            domain,
            tags,
        } => opens(
            ctx,
            "/analytics/country",
            "COUNTRY",
            &date_from,
            &date_to,
            &domain,
            &tags,
        ),
        Sub::UaName {
            date_from,
            date_to,
            domain,
            tags,
        } => opens(
            ctx,
            "/analytics/ua-name",
            "USER AGENT",
            &date_from,
            &date_to,
            &domain,
            &tags,
        ),
        Sub::UaType {
            date_from,
            date_to,
            domain,
            tags,
        } => opens(
            ctx,
            "/analytics/ua-type",
            "TYPE",
            &date_from,
            &date_to,
            &domain,
            &tags,
        ),
    }
}

/// Query shared by every analytics endpoint; only /analytics/date takes
/// group_by and events.
fn build_query(
    client: &Client,
    domain: &str,
    date_from: i64,
    date_to: i64,
    group_by: &str,
    tags: &[String],
    events: &[String],
) -> Result<Vec<(&'static str, String)>> {
    let mut query: Vec<(&str, String)> = Vec::new();
    if !domain.is_empty() {
        query.push(("domain_id", resolve_domain_id(client, domain)?));
    }
    query.push(("date_from", date_from.to_string()));
    query.push(("date_to", date_to.to_string()));
    if !group_by.is_empty() {
        query.push(("group_by", group_by.to_string()));
    }
    for t in tags {
        query.push(("tags[]", t.clone()));
    }
    for e in events {
        query.push(("event[]", e.clone()));
    }
    Ok(query)
}

#[allow(clippy::too_many_arguments)]
fn date(
    ctx: &Ctx,
    date_from: &str,
    date_to: &str,
    domain: &str,
    group_by: &str,
    tags: &[String],
    events: &[String],
) -> Result<()> {
    if events.is_empty() {
        bail!("missing required flag: --event\n\nExample:\n  mailersend analytics date --date-from 2025-01-01 --date-to 2025-01-30 --event sent,delivered");
    }

    let (date_from, date_to) = default_date_range(date_from, date_to)?;

    let client = ctx.client()?;
    let query = build_query(&client, domain, date_from, date_to, group_by, tags, events)?;
    let body = client.get_with("/analytics/date", &query)?;

    if ctx.json {
        return output::json(&body);
    }

    let mut headers: Vec<String> = vec!["DATE".to_string()];
    for e in events {
        headers.push(e.to_uppercase());
    }
    let header_refs: Vec<&str> = headers.iter().map(String::as_str).collect();

    let stats: Vec<Value> = body["data"]
        .get("stats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let rows: Vec<Vec<String>> = stats
        .iter()
        .map(|stat| {
            let mut row = vec![jstr(stat, "date")];
            for e in events {
                row.push(jint(stat, e).to_string());
            }
            row
        })
        .collect();

    output::table(&header_refs, &rows);
    Ok(())
}

fn opens(
    ctx: &Ctx,
    path: &str,
    name_header: &str,
    date_from: &str,
    date_to: &str,
    domain: &str,
    tags: &[String],
) -> Result<()> {
    let (date_from, date_to) = default_date_range(date_from, date_to)?;

    let client = ctx.client()?;
    let query = build_query(&client, domain, date_from, date_to, "", tags, &[])?;
    let body = client.get_with(path, &query)?;

    if ctx.json {
        return output::json(&body);
    }

    let stats: Vec<Value> = body["data"]
        .get("stats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let rows: Vec<Vec<String>> = stats
        .iter()
        .map(|stat| vec![jstr(stat, "name"), jint(stat, "count").to_string()])
        .collect();

    output::table(&[name_header, "COUNT"], &rows);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Mock;
    use serde_json::json;

    #[test]
    fn date_query_resolves_domain_and_sends_arrays() {
        let mock = Mock::start(|path| {
            if path == "/domains" {
                json!({"data": [{"id": "dom-1", "name": "example.com"}], "links": {"next": null}})
            } else {
                json!({"data": {"stats": []}})
            }
        });

        let q = build_query(
            &mock.client,
            "example.com",
            100,
            200,
            "weeks",
            &["welcome".to_string()],
            &["sent".to_string(), "opened".to_string()],
        )
        .unwrap();
        mock.client.get_with("/analytics/date", &q).unwrap();

        let reqs = mock.finish();
        let r = reqs.last().unwrap();
        assert_eq!(r.path(), "/analytics/date");
        assert_eq!(r.query_values("domain_id"), vec!["dom-1"]);
        assert_eq!(r.query_values("group_by"), vec!["weeks"]);
        assert_eq!(r.query_values("tags[]"), vec!["welcome"]);
        assert_eq!(r.query_values("event[]"), vec!["sent", "opened"]);
    }

    #[test]
    fn opens_query_has_no_group_by_or_events() {
        let mock = Mock::fixed(json!({}));
        let q = build_query(&mock.client, "", 1, 2, "", &[], &[]).unwrap();
        assert!(
            mock.finish().is_empty(),
            "no domain lookup without --domain"
        );
        assert_eq!(
            q,
            vec![("date_from", "1".to_string()), ("date_to", "2".to_string())]
        );
    }

    #[test]
    fn date_without_events_fails_before_any_request() {
        let err = date(&crate::testutil::ctx(false), "", "", "", "", &[], &[]).unwrap_err();
        assert!(err.to_string().contains("--event"), "got {err}");
    }
}
