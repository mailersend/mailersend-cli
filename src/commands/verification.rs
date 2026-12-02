use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::api;
use crate::cli::Ctx;
use crate::output;
use crate::prompt;
use crate::util::{jint, jpath, jstr};

#[derive(Args)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Verify a single email address
    #[command(arg_required_else_help = true)]
    Verify {
        /// email address to verify
        email: String,
    },
    /// Verify a single email address asynchronously
    #[command(arg_required_else_help = true)]
    VerifyAsync {
        /// email address to verify
        email: String,
    },
    /// Get async email verification status
    #[command(arg_required_else_help = true)]
    Status {
        /// async verification ID
        id: String,
    },
    /// Manage verification lists
    #[command(long_about = "List, create, verify, and inspect email verification lists.")]
    List {
        #[command(subcommand)]
        command: ListSub,
    },
}

#[derive(Subcommand)]
enum ListSub {
    /// List all verification lists
    List {
        /// maximum number of lists to return (0 = all)
        #[arg(long, default_value_t = 0)]
        limit: u64,
    },
    /// Get verification list details
    #[command(arg_required_else_help = true)]
    Get {
        /// verification list ID
        id: String,
        /// also list the emails with their results
        #[arg(long)]
        detailed: bool,
        /// with --detailed: page of emails to show
        #[arg(long, default_value_t = 1)]
        page: u64,
        /// with --detailed: emails per page (max 100)
        #[arg(long, default_value_t = 25)]
        limit: u64,
    },
    /// Create a verification list
    Create {
        /// name for the verification list (required unless --list-id)
        #[arg(long, default_value = "")]
        name: String,
        /// add the emails to this existing list instead of creating one
        #[arg(long, default_value = "")]
        list_id: String,
        /// start verification right after the upload (needs enough credits)
        #[arg(long)]
        verify: bool,
        /// comma-separated list of email addresses
        #[arg(long, value_delimiter = ',')]
        emails: Option<Vec<String>>,
        /// path to file with one email per line
        #[arg(long, default_value = "")]
        emails_file: String,
    },
    /// Start verification of a list
    #[command(arg_required_else_help = true)]
    Verify {
        /// verification list ID
        id: String,
        /// poll until verification completes
        #[arg(long)]
        wait: bool,
    },
    /// Get verification results for a list
    #[command(arg_required_else_help = true)]
    Results {
        /// verification list ID
        id: String,
        /// maximum number of results to return (0 = all)
        #[arg(long, default_value_t = 0)]
        limit: u64,
        /// filter by result, comma-separated (valid, catch_all, mailbox_full,
        /// role_based, unknown, failed, syntax_error, typo, mailbox_not_found,
        /// disposable, mailbox_blocked, queued, not_verified, temporary_failure)
        #[arg(long, value_delimiter = ',')]
        status: Vec<String>,
    },
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    match cmd.command {
        Sub::Verify { email } => verify(ctx, &email),
        Sub::VerifyAsync { email } => verify_async(ctx, &email),
        Sub::Status { id } => status(ctx, &id),
        Sub::List { command } => match command {
            ListSub::List { limit } => list_list(ctx, limit),
            ListSub::Get {
                id,
                detailed,
                page,
                limit,
            } => {
                let query: Vec<(&str, String)> = if detailed {
                    vec![
                        // Laravel's boolean rule takes 1/0, not the string "true".
                        ("detailed", "1".to_string()),
                        ("page", page.to_string()),
                        ("limit", limit.to_string()),
                    ]
                } else {
                    Vec::new()
                };
                list_get(ctx, &id, &query)
            }
            ListSub::Create {
                name,
                list_id,
                verify,
                emails,
                emails_file,
            } => list_create(ctx, &name, &list_id, verify, emails, &emails_file),
            ListSub::Verify { id, wait } => list_verify(ctx, &id, wait),
            ListSub::Results { id, limit, status } => list_results(ctx, &id, limit, &status),
        },
    }
}

fn fmt_datetime(s: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn fmt_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn verify(ctx: &Ctx, email: &str) -> Result<()> {
    let client = ctx.client()?;

    let body = client.post("/email-verification/verify", &json!({ "email": email }))?;

    if ctx.json {
        return output::json(&body);
    }

    let data = body.get("data").cloned().unwrap_or(Value::Null);

    let mut rows = vec![
        vec!["Email".to_string(), email.to_string()],
        vec!["Status".to_string(), jstr(&data, "status")],
    ];

    if let Some(info) = data.get("email").and_then(Value::as_object) {
        for key in ["local_part", "domain", "mx_found", "mx_record"] {
            if let Some(v) = info.get(key) {
                if !v.is_null() {
                    rows.push(vec![key.to_string(), fmt_value(v)]);
                }
            }
        }
    }

    output::table(&["FIELD", "VALUE"], &rows);
    Ok(())
}

fn verify_async(ctx: &Ctx, email: &str) -> Result<()> {
    let client = ctx.client()?;

    let body = client.post(
        "/email-verification/verify-async",
        &json!({ "email": email }),
    )?;

    if ctx.json {
        return output::json(&body);
    }

    let data = body.get("data").cloned().unwrap_or(Value::Null);

    let rows = vec![
        vec!["ID".to_string(), jstr(&data, "id")],
        vec!["Address".to_string(), jstr(&data, "address")],
        vec!["Status".to_string(), jstr(&data, "status")],
    ];

    output::table(&["FIELD", "VALUE"], &rows);
    Ok(())
}

fn status(ctx: &Ctx, id: &str) -> Result<()> {
    let client = ctx.client()?;

    let body = client.get(&format!("/email-verification/verify-async/{id}"))?;

    if ctx.json {
        return output::json(&body);
    }

    let data = body.get("data").cloned().unwrap_or(Value::Null);

    let mut rows = vec![
        vec!["ID".to_string(), jstr(&data, "id")],
        vec!["Address".to_string(), jstr(&data, "address")],
        vec!["Status".to_string(), jstr(&data, "status")],
    ];

    if let Some(result) = data.get("result") {
        if !result.is_null() {
            rows.push(vec!["Result".to_string(), result.to_string()]);
        }
    }
    if let Some(error) = data.get("error") {
        if !error.is_null() {
            rows.push(vec!["Error".to_string(), error.to_string()]);
        }
    }

    output::table(&["FIELD", "VALUE"], &rows);
    Ok(())
}

fn list_list(ctx: &Ctx, limit: u64) -> Result<()> {
    let client = ctx.client()?;

    let items = api::fetch_all_paged(&client, "/email-verification", &[], limit)?;

    if ctx.json {
        return output::json(&items);
    }

    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            vec![
                jstr(item, "id"),
                jstr(item, "name"),
                jint(item, "total").to_string(),
                jpath(item, "status.name"),
                fmt_datetime(&jstr(item, "created_at")),
            ]
        })
        .collect();

    output::table(&["ID", "NAME", "TOTAL", "STATUS", "CREATED AT"], &rows);
    Ok(())
}

fn list_get(ctx: &Ctx, id: &str, query: &[(&str, String)]) -> Result<()> {
    let client = ctx.client()?;

    let body = client.get_with(&format!("/email-verification/{id}"), query)?;

    if ctx.json {
        return output::json(&body);
    }

    let d = body.get("data").cloned().unwrap_or(Value::Null);

    let opt_value = |key: &str| -> String {
        match d.get(key) {
            None | Some(Value::Null) => String::new(),
            Some(v) => fmt_value(v),
        }
    };

    let stats = d.get("statistics").cloned().unwrap_or(Value::Null);

    let rows = vec![
        vec!["ID".to_string(), jstr(&d, "id")],
        vec!["Name".to_string(), jstr(&d, "name")],
        vec!["Total".to_string(), jint(&d, "total").to_string()],
        vec!["Status".to_string(), jpath(&d, "status.name")],
        vec!["Source".to_string(), jstr(&d, "source")],
        vec![
            "Verification Started".to_string(),
            opt_value("verification_started"),
        ],
        vec![
            "Verification Ended".to_string(),
            opt_value("verification_ended"),
        ],
        vec![
            "Created At".to_string(),
            fmt_datetime(&jstr(&d, "created_at")),
        ],
        vec![
            "Updated At".to_string(),
            fmt_datetime(&jstr(&d, "updated_at")),
        ],
        vec![String::new(), String::new()],
        vec!["--- Statistics ---".to_string(), String::new()],
        vec!["Valid".to_string(), jint(&stats, "valid").to_string()],
        vec![
            "Catch All".to_string(),
            jint(&stats, "catch_all").to_string(),
        ],
        vec![
            "Mailbox Full".to_string(),
            jint(&stats, "mailbox_full").to_string(),
        ],
        vec![
            "Role Based".to_string(),
            jint(&stats, "role_based").to_string(),
        ],
        vec!["Unknown".to_string(), jint(&stats, "unknown").to_string()],
        vec![
            "Syntax Error".to_string(),
            jint(&stats, "syntax_error").to_string(),
        ],
        vec!["Typo".to_string(), jint(&stats, "typo").to_string()],
        vec![
            "Mailbox Not Found".to_string(),
            jint(&stats, "mailbox_not_found").to_string(),
        ],
        vec![
            "Disposable".to_string(),
            jint(&stats, "disposable").to_string(),
        ],
        vec![
            "Mailbox Blocked".to_string(),
            jint(&stats, "mailbox_blocked").to_string(),
        ],
        vec!["Failed".to_string(), jint(&stats, "failed").to_string()],
    ];

    output::table(&["FIELD", "VALUE"], &rows);

    let emails = &d["emails"];
    if let Some(list) = emails["data"].as_array() {
        let rows: Vec<Vec<String>> = list
            .iter()
            .map(|e| vec![jstr(e, "address"), jstr(e, "result")])
            .collect();
        println!();
        output::table(&["EMAIL", "RESULT"], &rows);
        let p = &emails["pagination"];
        println!(
            "Page {} of {} ({} emails)",
            jint(p, "current_page"),
            jint(p, "last_page"),
            jint(p, "total")
        );
    }
    Ok(())
}

fn list_create(
    ctx: &Ctx,
    name: &str,
    list_id: &str,
    verify: bool,
    emails: Option<Vec<String>>,
    emails_file: &str,
) -> Result<()> {
    let client = ctx.client()?;

    let name = if list_id.is_empty() {
        prompt::require_arg(name, "name", "Verification list name")?
    } else {
        name.to_string()
    };

    let mut emails = emails.unwrap_or_default();
    if !emails_file.is_empty() {
        let data = std::fs::read_to_string(emails_file).context("failed to read emails file")?;
        for line in data.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                emails.push(trimmed.to_string());
            }
        }
    }

    if emails.is_empty() {
        bail!("provide emails via --emails or --emails-file");
    }

    let result = client.post(
        "/email-verification",
        &create_body(&name, list_id, verify, &emails),
    )?;

    if ctx.json {
        return output::json(&result);
    }

    let data = result.get("data").cloned().unwrap_or(Value::Null);
    output::success(&format!(
        "Verification list created: {} (ID: {})",
        jstr(&data, "name"),
        jstr(&data, "id")
    ));
    Ok(())
}

fn list_verify(ctx: &Ctx, id: &str, wait: bool) -> Result<()> {
    let client = ctx.client()?;

    let result = client.get(&format!("/email-verification/{id}/verify"))?;

    if !wait {
        if ctx.json {
            return output::json(&result);
        }

        output::success(&format!("Verification started for list {id}."));
        return Ok(());
    }

    loop {
        std::thread::sleep(std::time::Duration::from_secs(5));

        let poll = client.get(&format!("/email-verification/{id}"))?;
        let status_name = jpath(&poll, "data.status.name");

        eprintln!("Waiting... (status: {status_name})");

        if status_name == "verified" || status_name == "failed" {
            if ctx.json {
                return output::json(&poll);
            }

            if status_name == "verified" {
                output::success(&format!("Verification completed for list {id}."));
            } else {
                output::error(&format!("Verification failed for list {id}."));
            }
            return Ok(());
        }
    }
}

fn list_results(ctx: &Ctx, id: &str, limit: u64, statuses: &[String]) -> Result<()> {
    let client = ctx.client()?;
    let items = fetch_results(&client, id, limit, statuses)?;

    if ctx.json {
        return output::json(&items);
    }

    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| vec![jstr(item, "address"), jstr(item, "result"), String::new()])
        .collect();

    output::table(&["EMAIL", "RESULT", "REASON"], &rows);
    Ok(())
}

/// With `list_id` the emails are appended to that list and `name` may be empty.
fn create_body(name: &str, list_id: &str, verify: bool, emails: &[String]) -> Value {
    let mut body = json!({ "emails": emails });
    if !name.is_empty() {
        body["name"] = json!(name);
    }
    if !list_id.is_empty() {
        body["list_id"] = json!(list_id);
    }
    if verify {
        body["verify"] = json!(true);
    }
    body
}

/// Fetches list results. Each status goes out as `results[]`.
fn fetch_results(
    client: &api::Client,
    id: &str,
    limit: u64,
    statuses: &[String],
) -> Result<Vec<Value>> {
    let query: Vec<(&str, String)> = statuses
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| ("results[]", s.to_string()))
        .collect();
    api::fetch_all_paged(
        client,
        &format!("/email-verification/{id}/results"),
        &query,
        limit,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{empty_page, Mock};

    #[test]
    fn results_send_each_status_as_results_array() {
        let mock = Mock::fixed(empty_page());

        fetch_results(
            &mock.client,
            "list-1",
            0,
            &["valid".to_string(), "role_based".to_string()],
        )
        .unwrap();

        let reqs = mock.finish();
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].path(), "/email-verification/list-1/results");
        assert_eq!(
            reqs[0].query_values("results[]"),
            vec!["valid", "role_based"]
        );
    }

    #[test]
    fn results_without_status_send_no_filter() {
        let mock = Mock::fixed(empty_page());

        fetch_results(&mock.client, "list-1", 0, &[]).unwrap();

        let reqs = mock.finish();
        assert!(reqs[0].query_values("results[]").is_empty());
    }

    #[test]
    fn create_body_appends_and_verifies() {
        let emails = vec!["a@x.com".to_string()];
        assert_eq!(
            create_body("", "list-1", true, &emails),
            json!({"emails": ["a@x.com"], "list_id": "list-1", "verify": true})
        );
        assert_eq!(
            create_body("New", "", false, &emails),
            json!({"emails": ["a@x.com"], "name": "New"})
        );
    }
}
