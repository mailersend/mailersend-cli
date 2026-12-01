use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::api::{self, Client};
use crate::cli::Ctx;
use crate::output;
use crate::prompt;
use crate::util::{default_date_range, jpath, jstr, parse_date, resolve_domain_id};

#[derive(Args)]
#[command(
    long_about = "Manage DMARC monitors and read their reports. A monitor is \
addressed by its ID or by its domain name."
)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// List DMARC monitors
    List {
        /// maximum number of monitors to return (0 = all)
        #[arg(long, default_value_t = 0)]
        limit: u64,
        /// search monitors
        #[arg(long, default_value = "")]
        query: String,
        /// sort by created_at, updated_at, dmarc_valid or spf_status
        #[arg(long, default_value = "")]
        sort_by: String,
        /// sort order (asc or desc)
        #[arg(long, default_value = "")]
        order: String,
    },
    /// Create a DMARC monitor for a verified domain
    Create {
        /// domain name or ID (required)
        #[arg(long, default_value = "")]
        domain: String,
    },
    /// Set the DMARC record a monitor expects
    #[command(arg_required_else_help = true)]
    Update {
        /// monitor ID or domain name
        monitor: String,
        /// wanted DMARC record, e.g. "v=DMARC1; p=none; rua=mailto:..." (required)
        #[arg(long, default_value = "")]
        wanted_record: String,
    },
    /// Delete a DMARC monitor
    #[command(arg_required_else_help = true)]
    Delete {
        /// monitor ID or domain name
        monitor: String,
    },
    /// Aggregated report: one row per sending IP
    #[command(arg_required_else_help = true)]
    Report {
        /// monitor ID or domain name
        monitor: String,
        #[command(flatten)]
        filter: ReportFilter,
    },
    /// Detailed reports for one sending IP
    #[command(name = "ip-report", arg_required_else_help = true)]
    IpReport {
        /// monitor ID or domain name
        monitor: String,
        /// sending IP address
        ip: String,
        #[command(flatten)]
        filter: ReportFilter,
    },
    /// Organizations that sent reports, with report counts
    #[command(arg_required_else_help = true)]
    Sources {
        /// monitor ID or domain name
        monitor: String,
        /// start date as YYYY-MM-DD or unix timestamp (default: 7 days ago)
        #[arg(long, default_value = "")]
        date_from: String,
        /// end date as YYYY-MM-DD or unix timestamp (default: now)
        #[arg(long, default_value = "")]
        date_to: String,
        /// filter by status (accepted, rejected, quarantined)
        #[arg(long, default_value = "")]
        status: String,
    },
    /// Mark a sending IP as favorite
    #[command(arg_required_else_help = true)]
    Favorite {
        /// monitor ID or domain name
        monitor: String,
        /// sending IP address
        ip: String,
    },
    /// Remove a sending IP from favorites
    #[command(arg_required_else_help = true)]
    Unfavorite {
        /// monitor ID or domain name
        monitor: String,
        /// sending IP address
        ip: String,
    },
}

/// Filters shared by the aggregated and per-IP reports.
#[derive(Args, Default)]
struct ReportFilter {
    /// maximum number of rows to return (0 = all)
    #[arg(long, default_value_t = 0)]
    limit: u64,
    /// report date from, YYYY-MM-DD or unix timestamp
    #[arg(long, default_value = "")]
    date_from: String,
    /// report date to, YYYY-MM-DD or unix timestamp (needs --date-from)
    #[arg(long, default_value = "")]
    date_to: String,
    /// search text
    #[arg(long, default_value = "")]
    search: String,
    /// report category
    #[arg(long, default_value = "")]
    category: String,
    /// reporting organization
    #[arg(long, default_value = "")]
    source: String,
}

impl ReportFilter {
    fn query(&self) -> Result<Vec<(&'static str, String)>> {
        if self.date_from.is_empty() && !self.date_to.is_empty() {
            bail!("--date-to needs --date-from");
        }
        let mut q = Vec::new();
        if !self.date_from.is_empty() {
            q.push(("date_from", parse_date(&self.date_from)?.to_string()));
        }
        if !self.date_to.is_empty() {
            q.push(("date_to", parse_date(&self.date_to)?.to_string()));
        }
        for (key, value) in [
            ("search", &self.search),
            ("category", &self.category),
            ("report_source", &self.source),
        ] {
            if !value.is_empty() {
                q.push((key, value.clone()));
            }
        }
        Ok(q)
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
        Sub::Create { domain } => {
            let domain = prompt::require_arg(&domain, "domain", "Domain name or ID")?;
            let domain_id = resolve_domain_id(&client, &domain)?;
            let result = client.post("/dmarc-monitoring", &json!({ "domain_id": domain_id }))?;
            show_monitor(ctx, &result, "created")
        }
        Sub::Update {
            monitor,
            wanted_record,
        } => {
            let record = prompt::require_arg(&wanted_record, "wanted-record", "DMARC record")?;
            let id = resolve_monitor(&client, &monitor)?;
            let result = client.put(
                &format!("/dmarc-monitoring/{id}"),
                &json!({ "wanted_dmarc_record": record }),
            )?;
            show_monitor(ctx, &result, "updated")
        }
        Sub::Delete { monitor } => {
            let id = resolve_monitor(&client, &monitor)?;
            client.delete(&format!("/dmarc-monitoring/{id}"))?;
            done(
                ctx,
                json!({"status": "deleted", "id": id}),
                &format!("DMARC monitor {monitor} deleted."),
            )
        }
        Sub::Report { monitor, filter } => {
            let id = resolve_monitor(&client, &monitor)?;
            let items = fetch_report(&client, &format!("/dmarc-monitoring/{id}/report"), &filter)?;
            report(ctx, &items)
        }
        Sub::IpReport {
            monitor,
            ip,
            filter,
        } => {
            let id = resolve_monitor(&client, &monitor)?;
            let items = fetch_report(
                &client,
                &format!("/dmarc-monitoring/{id}/report/{ip}"),
                &filter,
            )?;
            ip_report(ctx, &items)
        }
        Sub::Sources {
            monitor,
            date_from,
            date_to,
            status,
        } => {
            let id = resolve_monitor(&client, &monitor)?;
            let (from, to) = default_date_range(&date_from, &date_to)?;
            let mut query = vec![("date_from", from.to_string()), ("date_to", to.to_string())];
            if !status.is_empty() {
                query.push(("status", status));
            }
            let body =
                client.get_with(&format!("/dmarc-monitoring/{id}/report-sources"), &query)?;
            sources(ctx, &body)
        }
        Sub::Favorite { monitor, ip } => {
            let id = resolve_monitor(&client, &monitor)?;
            set_favorite(&client, &id, &ip, true)?;
            done(
                ctx,
                json!({"status": "favorite", "ip": ip}),
                &format!("{ip} marked as favorite."),
            )
        }
        Sub::Unfavorite { monitor, ip } => {
            let id = resolve_monitor(&client, &monitor)?;
            set_favorite(&client, &id, &ip, false)?;
            done(
                ctx,
                json!({"status": "unfavorite", "ip": ip}),
                &format!("{ip} removed from favorites."),
            )
        }
    }
}

/// Accepts a monitor ID, or a domain name (contains a dot) that is looked up
/// in the monitor list.
fn resolve_monitor(client: &Client, id_or_domain: &str) -> Result<String> {
    if !id_or_domain.contains('.') {
        return Ok(id_or_domain.to_string());
    }
    let monitors = api::fetch_all_paged(client, "/dmarc-monitoring", &[], 0)?;
    monitors
        .iter()
        .find(|m| jpath(m, "domain.name").eq_ignore_ascii_case(id_or_domain))
        .map(|m| jstr(m, "id"))
        .ok_or_else(|| anyhow::anyhow!("no DMARC monitor for domain {id_or_domain:?}"))
}

fn fetch_report(client: &Client, path: &str, filter: &ReportFilter) -> Result<Vec<Value>> {
    api::fetch_all_paged(client, path, &filter.query()?, filter.limit)
}

fn set_favorite(client: &Client, monitor_id: &str, ip: &str, favorite: bool) -> Result<()> {
    let method = if favorite { "PUT" } else { "DELETE" };
    client.request(
        method,
        &format!("/dmarc-monitoring/{monitor_id}/favorite/{ip}"),
        &[],
        None,
    )?;
    Ok(())
}

fn done(ctx: &Ctx, json_out: Value, msg: &str) -> Result<()> {
    if ctx.json {
        return output::json(&json_out);
    }
    output::success(msg);
    Ok(())
}

fn yes_no(v: &Value, key: &str) -> String {
    match v.get(key).and_then(Value::as_bool) {
        Some(true) => "yes".to_string(),
        Some(false) => "no".to_string(),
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
    let items = api::fetch_all_paged(client, "/dmarc-monitoring", &q, limit)?;

    if ctx.json {
        return output::json(&items);
    }

    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|m| {
            vec![
                jstr(m, "id"),
                jpath(m, "domain.name"),
                yes_no(m, "dmarc_valid"),
                jstr(m, "spf_status"),
                jstr(m, "dmarc_record_checked_at"),
            ]
        })
        .collect();
    output::table(&["ID", "DOMAIN", "DMARC VALID", "SPF", "CHECKED AT"], &rows);
    Ok(())
}

fn show_monitor(ctx: &Ctx, result: &Value, verb: &str) -> Result<()> {
    if ctx.json {
        return output::json(result);
    }
    let d = &result["data"];
    output::success(&format!(
        "DMARC monitor {verb} for {} (ID: {}).",
        jpath(d, "domain.name"),
        jstr(d, "id")
    ));
    let rows = vec![
        vec!["Current Record".to_string(), jstr(d, "dmarc_record")],
        vec!["Wanted Record".to_string(), jstr(d, "wanted_dmarc_record")],
        vec!["DMARC Valid".to_string(), yes_no(d, "dmarc_valid")],
        vec!["SPF".to_string(), jstr(d, "spf_status")],
    ];
    output::table(&["FIELD", "VALUE"], &rows);
    Ok(())
}

fn report(ctx: &Ctx, items: &[Value]) -> Result<()> {
    if ctx.json {
        return output::json(&items);
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|r| {
            let mut ip = jstr(r, "ip_address");
            if r.get("is_favorite").and_then(Value::as_bool) == Some(true) {
                ip.push_str(" *");
            }
            vec![
                ip,
                jstr(r, "total_volume"),
                jstr(r, "passed_dmarc"),
                jstr(r, "passed_spf"),
                jstr(r, "passed_dkim"),
                jstr(r, "country_code"),
            ]
        })
        .collect();
    output::table(
        &[
            "IP (* favorite)",
            "VOLUME",
            "DMARC",
            "SPF",
            "DKIM",
            "COUNTRY",
        ],
        &rows,
    );
    Ok(())
}

fn ip_report(ctx: &Ctx, items: &[Value]) -> Result<()> {
    if ctx.json {
        return output::json(&items);
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|r| {
            vec![
                jstr(r, "created_at"),
                jstr(r, "report_source"),
                jstr(r, "total_volume"),
                jstr(r, "passed_dmarc"),
                jstr(r, "passed_spf"),
                jstr(r, "passed_dkim"),
                jstr(r, "applied_policy"),
            ]
        })
        .collect();
    output::table(
        &["DATE", "SOURCE", "VOLUME", "DMARC", "SPF", "DKIM", "POLICY"],
        &rows,
    );
    Ok(())
}

fn sources(ctx: &Ctx, body: &Value) -> Result<()> {
    if ctx.json {
        return output::json(body);
    }
    let rows: Vec<Vec<String>> = body["data"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| vec![jstr(s, "report_source"), jstr(s, "reports")])
                .collect()
        })
        .unwrap_or_default();
    output::table(&["SOURCE", "REPORTS"], &rows);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{empty_page, Mock};

    #[test]
    fn monitor_by_domain_name_is_looked_up() {
        let mock = Mock::fixed(json!({
            "data": [
                {"id": "mon-1", "domain": {"name": "a.com"}},
                {"id": "mon-2", "domain": {"name": "b.com"}}
            ],
            "links": {"next": null}
        }));

        assert_eq!(resolve_monitor(&mock.client, "B.com").unwrap(), "mon-2");
        assert!(resolve_monitor(&mock.client, "c.com").is_err());
        mock.finish();
    }

    #[test]
    fn monitor_id_needs_no_lookup() {
        let mock = Mock::fixed(json!({}));
        assert_eq!(resolve_monitor(&mock.client, "mon-1").unwrap(), "mon-1");
        assert!(mock.finish().is_empty());
    }

    #[test]
    fn report_filter_builds_query() {
        let f = ReportFilter {
            date_from: "2026-01-01".into(),
            date_to: "1767312000".into(),
            source: "google.com".into(),
            ..ReportFilter::default()
        };
        let q = f.query().unwrap();
        assert_eq!(
            q,
            vec![
                ("date_from", "1767225600".to_string()),
                ("date_to", "1767312000".to_string()),
                ("report_source", "google.com".to_string()),
            ]
        );
    }

    #[test]
    fn report_filter_rejects_date_to_alone() {
        let f = ReportFilter {
            date_to: "2026-01-02".into(),
            ..ReportFilter::default()
        };
        assert!(f.query().is_err());
    }

    #[test]
    fn ip_report_hits_ip_path() {
        let mock = Mock::fixed(empty_page());

        fetch_report(
            &mock.client,
            "/dmarc-monitoring/mon-1/report/192.0.2.1",
            &ReportFilter::default(),
        )
        .unwrap();

        let reqs = mock.finish();
        assert_eq!(reqs[0].path(), "/dmarc-monitoring/mon-1/report/192.0.2.1");
    }

    #[test]
    fn favorite_and_unfavorite_use_put_and_delete() {
        let mock = Mock::fixed(json!([]));

        set_favorite(&mock.client, "mon-1", "192.0.2.1", true).unwrap();
        set_favorite(&mock.client, "mon-1", "192.0.2.1", false).unwrap();

        let reqs = mock.finish();
        assert_eq!(reqs[0].method, "PUT");
        assert_eq!(reqs[1].method, "DELETE");
        assert_eq!(reqs[0].path(), "/dmarc-monitoring/mon-1/favorite/192.0.2.1");
        assert!(reqs[0].body.is_empty());
    }
}
