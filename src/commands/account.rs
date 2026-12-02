use anyhow::Result;
use clap::Args;
use serde_json::Value;

use crate::cli::Ctx;
use crate::output;
use crate::util::{jint, jpath, jstr};

#[derive(Args)]
#[command(
    long_about = "Show the account behind the API token: plan, email usage, \
rate limits, resource limits and add-ons. A limit of \"unlimited\" is -1 in --json."
)]
pub struct Cmd {}

pub fn run(ctx: &Ctx, _cmd: Cmd) -> Result<()> {
    let client = ctx.client()?;
    let body = client.get("/account")?;

    if ctx.json {
        return output::json(&body);
    }

    let d = body.get("data").cloned().unwrap_or(Value::Null);
    output::table(&["FIELD", "VALUE"], &account_rows(&d));
    Ok(())
}

/// `-1` means unlimited.
fn limit(n: i64) -> String {
    if n < 0 {
        "unlimited".to_string()
    } else {
        n.to_string()
    }
}

fn used_of(v: &Value) -> String {
    format!("{} / {}", jint(v, "used"), limit(jint(v, "limit")))
}

fn account_rows(d: &Value) -> Vec<Vec<String>> {
    let row = |k: &str, v: String| vec![k.to_string(), v];
    let mut rows = vec![
        row("Name", jstr(d, "name")),
        row("Status", jstr(d, "status")),
        row("Plan", jstr(d, "plan_type")),
        row(
            "Data Retention",
            format!("{} days", jint(d, "data_retention_days")),
        ),
        row(
            "Emails Sent",
            format!(
                "{} / {}",
                jpath(d, "emails.sent"),
                limit(jint(&d["emails"], "limit"))
            ),
        ),
        row("Emails Received", jpath(d, "emails.received")),
        row(
            "Rate Limit (req/min)",
            format!(
                "general {}, email {}, bulk email {}, activity {}",
                jpath(d, "rate_limits.general"),
                jpath(d, "rate_limits.email"),
                jpath(d, "rate_limits.bulk_email"),
                jpath(d, "rate_limits.activity"),
            ),
        ),
    ];

    const RESOURCES: [(&str, &str); 7] = [
        ("Domains", "domains"),
        ("Users", "users"),
        ("Free Accountant Seat", "free_accountant_seat"),
        ("Templates", "templates"),
        ("SMTP Users", "smtp_users"),
        ("API Tokens", "api_tokens"),
        ("Webhooks", "webhooks"),
    ];
    for (label, key) in RESOURCES {
        let r = &d["resources"][key];
        if r.is_object() {
            rows.push(row(label, used_of(r)));
        }
    }

    let addons = &d["addons"];
    let sms = &addons["sms"];
    if sms.is_object() {
        rows.push(row(
            "SMS Sent",
            format!("{} / {}", jint(sms, "sent"), limit(jint(sms, "limit"))),
        ));
        rows.push(row("SMS Received", jint(sms, "received").to_string()));
    }
    let wa = &addons["whatsapp"];
    if wa.is_object() {
        rows.push(row(
            "WhatsApp Sent",
            format!("{} / {}", jint(wa, "sent"), limit(jint(wa, "limit"))),
        ));
    }
    for (label, key) in [
        ("Phone Numbers", "phone_numbers"),
        ("Extra Domains", "domain_spaces"),
        ("Extra Retention Days", "data_retention_days"),
        ("Dedicated IPs", "dedicated_ips"),
    ] {
        if addons.get(key).is_some() {
            rows.push(row(label, jint(addons, key).to_string()));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({
            "name": "Acme Inc",
            "status": "approved",
            "plan_type": "starter",
            "data_retention_days": 7,
            "emails": {"sent": 12000, "received": 430, "limit": -1},
            "rate_limits": {"general": 60, "email": 120, "bulk_email": 10, "activity": 10},
            "resources": {
                "domains": {"used": 3, "limit": 10},
                "templates": {"used": 41, "limit": 250}
            },
            "addons": {
                "sms": {"sent": 120, "received": 30, "limit": -1},
                "whatsapp": null,
                "phone_numbers": 1,
                "domain_spaces": 2,
                "data_retention_days": 30,
                "dedicated_ips": 0
            }
        })
    }

    fn value<'a>(rows: &'a [Vec<String>], field: &str) -> Option<&'a str> {
        rows.iter().find(|r| r[0] == field).map(|r| r[1].as_str())
    }

    #[test]
    fn rows_show_plan_usage_and_limits() {
        let rows = account_rows(&sample());
        assert_eq!(value(&rows, "Plan"), Some("starter"));
        assert_eq!(value(&rows, "Emails Sent"), Some("12000 / unlimited"));
        assert_eq!(value(&rows, "Domains"), Some("3 / 10"));
        assert_eq!(value(&rows, "SMS Sent"), Some("120 / unlimited"));
        assert_eq!(value(&rows, "Phone Numbers"), Some("1"));
        assert_eq!(
            value(&rows, "Rate Limit (req/min)"),
            Some("general 60, email 120, bulk email 10, activity 10")
        );
    }

    #[test]
    fn rows_skip_missing_resources_and_addons() {
        let rows = account_rows(&sample());
        assert_eq!(value(&rows, "Users"), None);
        assert_eq!(value(&rows, "WhatsApp Sent"), None);
    }
}
