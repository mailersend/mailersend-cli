use anyhow::{anyhow, bail, Result};
use clap::{Args, Subcommand};
use serde_json::Value;

use crate::api::Client;
use crate::cli::Ctx;
use crate::output;
use crate::prompt;
use crate::util::{jint, jstr};

#[derive(Args)]
#[command(long_about = "Send bulk emails and check bulk email status.")]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Send bulk email
    Send {
        /// path to JSON file with email array (required)
        #[arg(long, default_value = "")]
        file: String,
    },
    /// Get bulk email status
    #[command(arg_required_else_help = true)]
    Status {
        /// bulk email ID
        bulk_email_id: String,
        /// poll every 5 seconds until the state is completed or failed
        #[arg(long)]
        wait: bool,
    },
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    let client = ctx.client()?;
    match cmd.command {
        Sub::Send { file } => send(ctx, &client, &file),
        Sub::Status {
            bulk_email_id,
            wait,
        } => {
            let body = if wait {
                wait_done(
                    &client,
                    &bulk_email_id,
                    std::time::Duration::from_secs(5),
                    WAIT_LIMIT,
                )?
            } else {
                client.get(&format!("/bulk-email/{bulk_email_id}"))?
            };
            status(ctx, &body)
        }
    }
}

fn send(ctx: &Ctx, client: &Client, file: &str) -> Result<()> {
    let file = prompt::require_arg(file, "file", "Path to JSON file")?;

    let data = std::fs::read_to_string(&file).map_err(|e| anyhow!("failed to read file: {e}"))?;

    let messages: Vec<Value> =
        serde_json::from_str(&data).map_err(|e| anyhow!("invalid JSON in file: {e}"))?;

    let result = client.post("/bulk-email", &Value::Array(messages))?;

    if ctx.json {
        return output::json(&result);
    }

    output::success(&format!(
        "Bulk email sent. ID: {}",
        jstr(&result, "bulk_email_id")
    ));
    Ok(())
}

fn fmt_time(s: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|_| s.to_string())
}

/// How long `status --wait` polls before giving up.
const WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Polls until the state is `completed` or `failed`, for at most `limit`.
/// Progress goes to stderr so `--json` output stays clean.
fn wait_done(
    client: &Client,
    id: &str,
    every: std::time::Duration,
    limit: std::time::Duration,
) -> Result<Value> {
    let start = std::time::Instant::now();
    loop {
        let body = client.get(&format!("/bulk-email/{id}"))?;
        let state = jstr(&body["data"], "state");
        if state == "completed" || state == "failed" {
            return Ok(body);
        }
        if start.elapsed() >= limit {
            bail!(
                "timed out after {} minutes waiting for bulk email {id}; last state: {state}",
                limit.as_secs() / 60
            );
        }
        eprintln!("Waiting... (state: {state})");
        std::thread::sleep(every);
    }
}

fn status(ctx: &Ctx, body: &Value) -> Result<()> {
    if ctx.json {
        return output::json(body);
    }

    let d = body.get("data").cloned().unwrap_or(Value::Null);
    let messages = d
        .get("messages_id")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();

    let rows = vec![
        vec!["ID".to_string(), jstr(&d, "id")],
        vec!["State".to_string(), jstr(&d, "state")],
        vec![
            "Total Recipients".to_string(),
            jint(&d, "total_recipients_count").to_string(),
        ],
        vec![
            "Suppressed Recipients".to_string(),
            jint(&d, "suppressed_recipients_count").to_string(),
        ],
        vec![
            "Validation Errors".to_string(),
            jint(&d, "validation_errors_count").to_string(),
        ],
        vec!["Messages".to_string(), messages],
        vec!["Created At".to_string(), fmt_time(&jstr(&d, "created_at"))],
        vec!["Updated At".to_string(), fmt_time(&jstr(&d, "updated_at"))],
    ];

    output::table(&["FIELD", "VALUE"], &rows);

    // Keyed by request position (validation) or message ID (suppression).
    for (title, key) in [
        ("Validation errors", "validation_errors"),
        ("Suppressed recipients", "suppressed_recipients"),
    ] {
        let v = &d[key];
        let empty = v.is_null()
            || v.as_object().is_some_and(|o| o.is_empty())
            || v.as_array().is_some_and(|a| a.is_empty());
        if !empty {
            println!("\n{title}:\n{}", serde_json::to_string_pretty(v)?);
        }
    }
    if jstr(&d, "state") == "failed" {
        output::error("Bulk email failed.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn wait_polls_until_completed() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mock = crate::testutil::Mock::start(move |_| {
            let n = c.fetch_add(1, Ordering::SeqCst);
            let state = if n < 2 { "queued" } else { "completed" };
            json!({"data": {"id": "b-1", "state": state}})
        });

        let body = wait_done(
            &mock.client,
            "b-1",
            std::time::Duration::from_millis(1),
            WAIT_LIMIT,
        )
        .unwrap();

        assert_eq!(body["data"]["state"], "completed");
        let reqs = mock.finish();
        assert_eq!(reqs.len(), 3);
        assert!(reqs.iter().all(|r| r.path() == "/bulk-email/b-1"));
    }

    #[test]
    fn status_prints_errors_without_failing() {
        let body = json!({"data": {
            "id": "b-1", "state": "failed",
            "validation_errors": {"message.0": ["The from.email field is required."]},
            "suppressed_recipients": null
        }});
        status(&crate::testutil::ctx(false), &body).unwrap();
    }

    #[test]
    fn wait_gives_up_after_the_limit() {
        let mock = crate::testutil::Mock::fixed(json!({"data": {"id": "b-1", "state": "queued"}}));

        let err = wait_done(
            &mock.client,
            "b-1",
            std::time::Duration::from_millis(1),
            std::time::Duration::ZERO,
        )
        .unwrap_err();

        mock.finish();
        assert!(err.to_string().contains("last state: queued"), "got {err}");
    }
}
