use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::api::Client;

use crate::cli::Ctx;
use crate::output;
use crate::util::{jint, jpath, jstr};

#[derive(Args)]
#[command(
    long_about = "Show the account behind the API token: plan, email usage, \
rate limits, resource limits and add-ons. A limit of \"unlimited\" is -1 in --json."
)]
pub struct Cmd {
    #[command(subcommand)]
    command: Option<Sub>,
}

#[derive(Subcommand)]
enum Sub {
    /// Show the account approval status and the approval form
    #[command(
        long_about = "Show whether the account is approved, whether the approval form \
can be sent now and what is missing first, the allowed answers and the answers saved before.\n\n\
'mailersend account approval submit' sends the form."
    )]
    Approval {
        #[command(subcommand)]
        command: Option<ApprovalSub>,
    },
}

#[derive(Subcommand)]
enum ApprovalSub {
    /// Send the account approval form
    #[command(
        long_about = "Send the account approval form. Only the given answers are sent. \
'mailersend account approval' lists the allowed values for --types and --marketing-sources. \
Email examples can be added in the app only."
    )]
    Submit(SubmitArgs),
}

#[derive(Args, Default)]
struct SubmitArgs {
    /// company website
    #[arg(long)]
    website: Option<String>,
    /// what the company does, 50 to 1024 characters
    #[arg(long)]
    about_company: Option<String>,
    /// types of email the account sends, comma-separated (transactional, marketing, other)
    #[arg(long, value_delimiter = ',')]
    types: Option<Vec<String>>,
    /// the other type of email, with --types other
    #[arg(long)]
    other_message_type: Option<String>,
    /// how the account uses MailerSend
    #[arg(long)]
    use_case: Option<String>,
    /// where marketing recipients come from, comma-separated, with --types marketing
    #[arg(long, value_delimiter = ',')]
    marketing_sources: Option<Vec<String>>,
    /// the other marketing source, with --marketing-sources Other
    #[arg(long)]
    other_marketing_source: Option<String>,
    /// URLs of the sign-up forms, with --types marketing
    #[arg(long)]
    marketing_opt_in_urls: Option<String>,
    /// how the website relates to the sending domain, when they differ
    #[arg(long)]
    domain_relation: Option<String>,
    /// whether sign-ups confirm by email, with --types marketing
    #[arg(long, value_parser = ["yes", "no"])]
    double_opt_in: Option<String>,
    /// how consent is collected, with --double-opt-in yes
    #[arg(long)]
    double_opt_in_consent: Option<String>,
    /// company country
    #[arg(long)]
    country: Option<String>,
    /// company state
    #[arg(long)]
    state: Option<String>,
    /// company phone
    #[arg(long)]
    phone: Option<String>,
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    match cmd.command {
        None => show(ctx),
        Some(Sub::Approval { command: None }) => approval_show(ctx, &ctx.client()?),
        Some(Sub::Approval {
            command: Some(ApprovalSub::Submit(answers)),
        }) => approval_submit(ctx, &ctx.client()?, &answers),
    }
}

/// The form body: only the answers that were given.
fn submit_body(a: &SubmitArgs) -> Value {
    let mut body = serde_json::Map::new();
    let texts = [
        ("website", &a.website),
        ("about_company", &a.about_company),
        ("other_message_type", &a.other_message_type),
        ("use_case", &a.use_case),
        ("other_marketing_source", &a.other_marketing_source),
        ("marketing_opt_in_urls", &a.marketing_opt_in_urls),
        ("domain_relation", &a.domain_relation),
        ("double_opt_in", &a.double_opt_in),
        ("double_opt_in_consent", &a.double_opt_in_consent),
        ("country", &a.country),
        ("state", &a.state),
        ("phone", &a.phone),
    ];
    for (key, value) in texts {
        if let Some(v) = value {
            body.insert(key.to_string(), json!(v));
        }
    }
    for (key, list) in [
        ("types", &a.types),
        ("marketing_sources", &a.marketing_sources),
    ] {
        if let Some(list) = list {
            body.insert(key.to_string(), json!(list));
        }
    }
    Value::Object(body)
}

/// A value on one line: lists joined, nothing for null or an empty list.
fn flat(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(flat)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

/// Status, what is missing, the allowed values and the saved answers.
fn approval_rows(d: &Value) -> Vec<Vec<String>> {
    let row = |k: &str, v: String| vec![k.to_string(), v];
    let or = |v: String, empty: &str| if v.is_empty() { empty.to_string() } else { v };
    let can_submit = if d["can_submit"].as_bool().unwrap_or(false) {
        "yes"
    } else {
        "no"
    };
    let mut rows = vec![
        row("Status", jstr(d, "status")),
        row("Can Submit", can_submit.to_string()),
        row("Missing", or(flat(&d["missing"]), "nothing")),
        row("Attempts Left", flat(&d["attempts_left"])),
    ];
    let reason = flat(&d["rejection_reason"]);
    if !reason.is_empty() {
        rows.push(row("Rejection Reason", reason));
    }
    rows.push(row(
        "Verified Domains",
        or(flat(&d["verified_domains"]), "none"),
    ));
    for section in [("Allowed", "options"), ("Saved", "answers")] {
        if let Some(fields) = d[section.1].as_object() {
            for (key, value) in fields {
                let value = flat(value);
                if !value.is_empty() {
                    rows.push(row(&format!("{} {key}", section.0), value));
                }
            }
        }
    }
    rows
}

fn approval_show(ctx: &Ctx, client: &Client) -> Result<()> {
    let body = client.get("/account/approval")?;
    if ctx.json {
        return output::json(&body);
    }
    output::table(&["FIELD", "VALUE"], &approval_rows(&body["data"]));
    Ok(())
}

/// Sends the form. A form that can't be sent now names what is missing.
fn send_approval(client: &Client, body: &Value) -> Result<Value> {
    client.post("/account/approval", body).map_err(|e| {
        let missing = e
            .downcast_ref::<crate::api::ApiError>()
            .filter(|api| api.status == 409)
            .and_then(|api| api.raw_body.as_ref())
            .map(|raw| flat(&raw["missing"]))
            .filter(|m| !m.is_empty());
        match missing {
            Some(missing) => anyhow::anyhow!("{e} Missing: {missing}."),
            None => e,
        }
    })
}

fn approval_submit(ctx: &Ctx, client: &Client, answers: &SubmitArgs) -> Result<()> {
    let body = send_approval(client, &submit_body(answers))?;
    if ctx.json {
        return output::json(&body);
    }
    output::success(&format!(
        "Approval form sent. Status: {}",
        jpath(&body, "data.status")
    ));
    Ok(())
}

fn show(ctx: &Ctx) -> Result<()> {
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

    use crate::testutil::{ctx, Mock, Reply};
    use clap::Parser;

    #[derive(Parser)]
    struct Wrap {
        #[command(flatten)]
        cmd: Cmd,
    }

    fn submit_args(args: &[&str]) -> SubmitArgs {
        let full = [&["x", "approval", "submit"][..], args].concat();
        match Wrap::try_parse_from(full).unwrap().cmd.command {
            Some(Sub::Approval {
                command: Some(ApprovalSub::Submit(a)),
            }) => a,
            _ => panic!("not approval submit"),
        }
    }

    #[test]
    fn plain_account_and_approval_still_parse() {
        assert!(Wrap::try_parse_from(["x"]).unwrap().cmd.command.is_none());
        assert!(matches!(
            Wrap::try_parse_from(["x", "approval"]).unwrap().cmd.command,
            Some(Sub::Approval { command: None })
        ));
        assert!(
            Wrap::try_parse_from(["x", "approval", "submit", "--double-opt-in", "maybe"]).is_err()
        );
    }

    #[test]
    fn submit_body_has_only_the_given_answers_with_lists_as_arrays() {
        let a = submit_args(&[
            "--website",
            "https://acme.example",
            "--types",
            "transactional,marketing",
            "--marketing-sources",
            "Website,Other",
            "--double-opt-in",
            "yes",
            "--use-case",
            "Order receipts and a monthly newsletter",
        ]);

        assert_eq!(
            submit_body(&a),
            json!({
                "website": "https://acme.example",
                "types": ["transactional", "marketing"],
                "marketing_sources": ["Website", "Other"],
                "double_opt_in": "yes",
                "use_case": "Order receipts and a monthly newsletter"
            })
        );
        assert_eq!(submit_body(&submit_args(&[])), json!({}));
    }

    fn approval_sample() -> Value {
        json!({
            "status": "pending",
            "can_submit": false,
            "missing": ["verified_domain"],
            "attempts_left": 3,
            "rejection_reason": null,
            "verified_domains": [],
            "options": {
                "types": ["transactional", "marketing", "other"],
                "marketing_sources": ["Website", "Other"],
                "double_opt_in": ["yes", "no"]
            },
            "answers": {
                "website": "https://acme.example",
                "about_company": null,
                "types": ["transactional"],
                "marketing_sources": []
            }
        })
    }

    #[test]
    fn approval_rows_show_the_state_the_options_and_the_saved_answers() {
        let rows = approval_rows(&approval_sample());

        assert_eq!(value(&rows, "Status"), Some("pending"));
        assert_eq!(value(&rows, "Can Submit"), Some("no"));
        assert_eq!(value(&rows, "Missing"), Some("verified_domain"));
        assert_eq!(value(&rows, "Attempts Left"), Some("3"));
        assert_eq!(value(&rows, "Verified Domains"), Some("none"));
        assert_eq!(
            value(&rows, "Allowed types"),
            Some("transactional, marketing, other")
        );
        assert_eq!(
            value(&rows, "Allowed marketing_sources"),
            Some("Website, Other")
        );
        assert_eq!(value(&rows, "Saved website"), Some("https://acme.example"));
        assert_eq!(value(&rows, "Saved types"), Some("transactional"));
        // Empty answers and a missing rejection reason are left out.
        assert_eq!(value(&rows, "Saved about_company"), None);
        assert_eq!(value(&rows, "Saved marketing_sources"), None);
        assert_eq!(value(&rows, "Rejection Reason"), None);
    }

    #[test]
    fn approval_show_reads_the_approval_endpoint() {
        let mock = Mock::fixed(json!({ "data": approval_sample() }));

        approval_show(&ctx(false), &mock.client).unwrap();

        let reqs = mock.finish();
        assert_eq!(
            (reqs[0].method.as_str(), reqs[0].path()),
            ("GET", "/account/approval")
        );
    }

    #[test]
    fn submit_posts_the_answers() {
        let mock = Mock::fixed(json!({ "data": {"status": "in_review"} }));

        let body =
            send_approval(&mock.client, &json!({"website": "https://acme.example"})).unwrap();

        assert_eq!(body["data"]["status"], "in_review");
        let reqs = mock.finish();
        assert_eq!(
            (reqs[0].method.as_str(), reqs[0].path()),
            ("POST", "/account/approval")
        );
        assert_eq!(reqs[0].json(), json!({"website": "https://acme.example"}));
    }

    #[test]
    fn a_form_that_cannot_be_sent_names_what_is_missing() {
        let mock = Mock::scripted(|_| {
            Reply::status(
                409,
                json!({
                    "error": "approval_not_allowed",
                    "message": "The approval form can't be sent now. Check status and missing.",
                    "status": "pending",
                    "missing": ["verified_domain"]
                }),
            )
        });

        let err = send_approval(&mock.client, &json!({}))
            .unwrap_err()
            .to_string();

        assert!(err.contains("can't be sent now"), "{err}");
        assert!(err.contains("Missing: verified_domain"), "{err}");
        mock.finish();
    }
}
