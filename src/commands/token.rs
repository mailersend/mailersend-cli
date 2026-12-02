use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Map, Value};

use crate::api::{self, Client};
use crate::cli::Ctx;
use crate::envfile;
use crate::output;
use crate::prompt;
use crate::util::{jpath, jstr, resolve_domain_id};

#[derive(Args)]
#[command(long_about = "List, view, create, update, and delete API tokens.")]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// List API tokens
    List {
        /// maximum number of tokens to return (0 = all)
        #[arg(long, default_value_t = 0)]
        limit: u64,
    },
    /// Get API token details
    #[command(arg_required_else_help = true)]
    Get {
        /// token ID
        id: String,
    },
    /// Create an API token
    #[command(long_about = "Create an API token.\n\n\
Scopes: email_full, domains_read, domains_full, activity_read, activity_full, \
analytics_read, analytics_full, tokens_full, webhooks_full, templates_full, \
suppressions_read, suppressions_full, sms_full, sms_read, email_verification_read, \
email_verification_full, inbounds_full, recipients_read, recipients_full, \
sender_identity_read, sender_identity_full, users_read, users_full, smtp_users_read, \
smtp_users_full, dmarc_monitoring_read, dmarc_monitoring_full, \
blocklist_monitoring_read, blocklist_monitoring_full, whatsapp_read, whatsapp_full")]
    Create {
        /// token name (required)
        #[arg(long, default_value = "")]
        name: String,
        /// domain name or ID (omit for a token not tied to one domain)
        #[arg(long, default_value = "")]
        domain: String,
        /// token scopes, comma-separated (required; see --help for the list)
        #[arg(long, value_delimiter = ',')]
        scopes: Option<Vec<String>>,
        /// write the token to this env file instead of printing it
        #[arg(long, value_name = "FILE")]
        save_to: Option<std::path::PathBuf>,
        /// env variable name for --save-to
        #[arg(long, default_value = "MAILERSEND_API_KEY", requires = "save_to")]
        env_key: String,
    },
    /// Update an API token
    #[command(arg_required_else_help = true)]
    Update {
        /// token ID
        id: String,
        /// token name
        #[arg(long)]
        name: Option<String>,
    },
    /// Update API token status (pause/unpause)
    #[command(arg_required_else_help = true)]
    UpdateStatus {
        /// token ID
        id: String,
        /// token status: pause or unpause (required)
        #[arg(long, default_value = "")]
        status: String,
    },
    /// Delete an API token
    #[command(arg_required_else_help = true)]
    Delete {
        /// token ID
        id: String,
    },
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    match cmd.command {
        Sub::List { limit } => list(ctx, limit),
        Sub::Get { id } => get(ctx, &id),
        Sub::Create {
            name,
            domain,
            scopes,
            save_to,
            env_key,
        } => create(ctx, &name, &domain, scopes, save_to.map(|f| (f, env_key))),
        Sub::Update { id, name } => update(ctx, &id, name),
        Sub::UpdateStatus { id, status } => update_status(ctx, &id, &status),
        Sub::Delete { id } => delete(ctx, &id),
    }
}

fn fetch_tokens(client: &Client, limit: u64) -> Result<Vec<Value>> {
    api::fetch_all_paged(client, "/token", &[], limit)
}

fn list(ctx: &Ctx, limit: u64) -> Result<()> {
    let client = ctx.client()?;

    let items = fetch_tokens(&client, limit)?;

    if ctx.json {
        return output::json(&items);
    }

    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|t| {
            vec![
                jstr(t, "id"),
                jstr(t, "name"),
                jstr(t, "status"),
                jstr(t, "created_at"),
            ]
        })
        .collect();

    output::table(&["ID", "NAME", "STATUS", "CREATED AT"], &rows);
    Ok(())
}

fn get(ctx: &Ctx, id: &str) -> Result<()> {
    let client = ctx.client()?;

    let body = client.get(&format!("/token/{id}"))?;

    if ctx.json {
        return output::json(&body);
    }

    let d = &body["data"];
    let rows = vec![
        vec!["ID".to_string(), jstr(d, "id")],
        vec!["Name".to_string(), jstr(d, "name")],
        vec!["Status".to_string(), jstr(d, "status")],
        vec!["Created At".to_string(), jstr(d, "created_at")],
    ];
    output::table(&["FIELD", "VALUE"], &rows);
    Ok(())
}

// `domain_id` is optional: without it the token is not tied to one domain.
fn create_token(client: &Client, name: &str, domain_id: &str, scopes: &[String]) -> Result<Value> {
    let mut body = json!({ "name": name, "scopes": scopes });
    if !domain_id.is_empty() {
        body["domain_id"] = json!(domain_id);
    }
    client.post("/token", &body)
}

/// Creates the token and writes it to the env file. Returns the response
/// without the token, so nothing that prints it can leak it.
fn create_saved(
    client: &Client,
    name: &str,
    domain_id: &str,
    scopes: &[String],
    file: &std::path::Path,
    env_key: &str,
) -> Result<Value> {
    // Before the create: the token is returned only once.
    let target = envfile::Target::prepare(file, &[env_key.to_string()])?;

    let quiet = client.clone().without_body_log();
    let mut result = match create_token(&quiet, name, domain_id, scopes) {
        Ok(r) => r,
        Err(e) => {
            target.abandon();
            return Err(e);
        }
    };

    let id = jpath(&result, "data.id");
    let token = result["data"]
        .as_object_mut()
        .and_then(|d| d.remove("accessToken"))
        .and_then(|t| t.as_str().map(str::to_string))
        .filter(|t| !t.is_empty());
    let Some(token) = token else {
        target.abandon();
        bail!("the API returned no access token for token {id}, nothing was saved");
    };

    target
        .save(&[(env_key.to_string(), token)])
        .with_context(|| {
            format!(
                "token {id} was created but could not be saved to {}. Delete it with \
'mailersend token delete {id}' and create a new one",
                file.display()
            )
        })?;

    result["saved_to"] = json!(file.display().to_string());
    result["env_key"] = json!(env_key);
    Ok(result)
}

fn create(
    ctx: &Ctx,
    name: &str,
    domain: &str,
    scopes: Option<Vec<String>>,
    save: Option<(std::path::PathBuf, String)>,
) -> Result<()> {
    let client = ctx.client()?;

    let name = prompt::require_arg(name, "name", "Token name")?;
    let domain_id = if domain.is_empty() {
        String::new()
    } else {
        resolve_domain_id(&client, domain)?
    };
    let scopes = prompt::require_slice_arg(&scopes.unwrap_or_default(), "scopes", "Token scopes")?;

    if let Some((file, env_key)) = save {
        let result = create_saved(&client, &name, &domain_id, &scopes, &file, &env_key)?;
        if ctx.json {
            return output::json(&result);
        }
        output::success(&format!(
            "Token created successfully. ID: {}. Saved to {} as {env_key}.",
            jpath(&result, "data.id"),
            file.display()
        ));
        return Ok(());
    }

    let result = create_token(&client, &name, &domain_id, &scopes)?;

    if ctx.json {
        return output::json(&result);
    }

    output::success(&format!(
        "Token created successfully. ID: {}",
        jpath(&result, "data.id")
    ));
    let access_token = jpath(&result, "data.accessToken");
    if !access_token.is_empty() {
        println!("Access Token: {access_token}");
    }
    Ok(())
}

fn update_token(client: &Client, id: &str, name: Option<&str>) -> Result<Value> {
    let mut payload = Map::new();
    if let Some(name) = name {
        payload.insert("name".to_string(), json!(name));
    }
    client.put(&format!("/token/{id}"), &Value::Object(payload))
}

fn update(ctx: &Ctx, id: &str, name: Option<String>) -> Result<()> {
    let client = ctx.client()?;

    let result = update_token(&client, id, name.as_deref())?;

    if ctx.json {
        return output::json(&result);
    }

    output::success(&format!("Token {id} updated successfully."));
    Ok(())
}

fn update_token_status(client: &Client, id: &str, status: &str) -> Result<Value> {
    client.put(
        &format!("/token/{id}/settings"),
        &json!({ "status": status }),
    )
}

fn update_status(ctx: &Ctx, id: &str, status: &str) -> Result<()> {
    let client = ctx.client()?;

    let status = prompt::require_arg(status, "status", "Token status (pause or unpause)")?;

    let result = update_token_status(&client, id, &status)?;

    if ctx.json {
        return output::json(&result);
    }

    output::success(&format!("Token {id} status updated to {status}."));
    Ok(())
}

fn delete(ctx: &Ctx, id: &str) -> Result<()> {
    let client = ctx.client()?;

    client.delete(&format!("/token/{id}"))?;

    output::success(&format!("Token {id} deleted successfully."));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ENV_LOCK;
    use std::sync::{mpsc, Arc};

    struct Mock {
        server: Arc<tiny_http::Server>,
        rx: mpsc::Receiver<String>,
        handle: std::thread::JoinHandle<()>,
    }

    impl Mock {
        fn start() -> (Self, String) {
            let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
            let base = format!("http://{}", server.server_addr().to_ip().unwrap());
            let (tx, rx) = mpsc::channel();
            let srv = server.clone();
            let handle = std::thread::spawn(move || {
                for mut req in srv.incoming_requests() {
                    let mut body = String::new();
                    req.as_reader()
                        .read_to_string(&mut body)
                        .expect("read request body");
                    let _ = tx.send(format!("{} {} {}", req.method().as_str(), req.url(), body));
                    const LIST_BODY: &str = r#"{
                        "data": [
                            {"id": "tok-1", "name": "ci", "status": "unpaused",
                             "created_at": "2024-01-15T10:00:00Z"}
                        ],
                        "links": {"next": ""},
                        "meta": {"current_page": 1, "last_page": 1, "per_page": 25, "total": 1}
                    }"#;
                    const SINGLE_BODY: &str = r#"{
                        "data": {"id": "tok-1", "name": "ci", "status": "unpaused",
                                 "accessToken": "ms-secret", "created_at": "2024-01-15T10:00:00Z"}
                    }"#;
                    let path = req.url().split('?').next().unwrap_or("");
                    let resp_body = if path == "/token" && req.method().as_str() == "GET" {
                        LIST_BODY
                    } else {
                        SINGLE_BODY
                    };
                    let resp = tiny_http::Response::from_string(resp_body).with_header(
                        tiny_http::Header::from_bytes(
                            &b"Content-Type"[..],
                            &b"application/json"[..],
                        )
                        .unwrap(),
                    );
                    let _ = req.respond(resp);
                }
            });
            (Mock { server, rx, handle }, base)
        }

        fn finish(self) -> Vec<String> {
            self.server.unblock();
            let _ = self.handle.join();
            self.rx.try_iter().collect()
        }
    }

    fn client_for(base: &str) -> Client {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("MAILERSEND_API_BASE_URL", base);
        let client = Client::new("test-token".into(), false);
        std::env::remove_var("MAILERSEND_API_BASE_URL");
        client
    }

    #[test]
    fn list_requests_token_endpoint() {
        let (mock, base) = Mock::start();
        let client = client_for(&base);

        let items = fetch_tokens(&client, 0).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(jstr(&items[0], "id"), "tok-1");

        let reqs = mock.finish();
        assert!(
            reqs.iter().any(|r| r.starts_with("GET /token?")),
            "expected GET /token, got {reqs:?}"
        );
    }

    #[test]
    fn create_posts_scopes_body() {
        let (mock, base) = Mock::start();
        let client = client_for(&base);

        let result = create_token(
            &client,
            "ci",
            "dom-1",
            &["domains.read".to_string(), "emails.send".to_string()],
        )
        .unwrap();
        assert_eq!(jpath(&result, "data.id"), "tok-1");

        let reqs = mock.finish();
        assert!(
            reqs.iter().any(|r| r.starts_with("POST /token ")
                && r.contains(r#""name":"ci""#)
                && r.contains(r#""domain_id":"dom-1""#)
                && r.contains(r#""scopes":["domains.read","emails.send"]"#)),
            "expected POST /token with name/domain_id/scopes body, got {reqs:?}"
        );
    }

    #[test]
    fn create_without_domain_omits_domain_id() {
        let (mock, base) = Mock::start();
        let client = client_for(&base);

        create_token(&client, "ci", "", &["domains.read".to_string()]).unwrap();

        let reqs = mock.finish();
        let post = reqs
            .iter()
            .find(|r| r.starts_with("POST /token "))
            .expect("POST /token");
        assert!(!post.contains("domain_id"), "got {post}");
    }

    #[test]
    fn update_puts_name_when_provided() {
        let (mock, base) = Mock::start();
        let client = client_for(&base);

        update_token(&client, "tok-1", Some("renamed")).unwrap();
        update_token(&client, "tok-1", None).unwrap();

        let reqs = mock.finish();
        assert!(
            reqs.iter()
                .any(|r| r == "PUT /token/tok-1 {\"name\":\"renamed\"}"),
            "expected PUT /token/tok-1 with name body, got {reqs:?}"
        );
        assert!(
            reqs.iter().any(|r| r == "PUT /token/tok-1 {}"),
            "expected empty body when no flags changed, got {reqs:?}"
        );
    }

    #[test]
    fn update_status_puts_settings_endpoint() {
        let (mock, base) = Mock::start();
        let client = client_for(&base);

        update_token_status(&client, "tok-1", "pause").unwrap();

        let reqs = mock.finish();
        assert!(
            reqs.iter()
                .any(|r| r == "PUT /token/tok-1/settings {\"status\":\"pause\"}"),
            "expected PUT /token/tok-1/settings with status body, got {reqs:?}"
        );
    }

    #[test]
    fn get_requests_token_by_id() {
        let (mock, base) = Mock::start();
        let client = client_for(&base);

        let body = client.get("/token/tok-1").unwrap();
        assert_eq!(jpath(&body, "data.id"), "tok-1");

        let reqs = mock.finish();
        assert!(
            reqs.iter().any(|r| r == "GET /token/tok-1 "),
            "expected GET /token/tok-1, got {reqs:?}"
        );
    }

    use crate::testutil::{Mock as HttpMock, Reply};

    fn env_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ms-cli-token-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(".env")
    }

    #[test]
    fn save_to_writes_the_token_to_the_file_and_keeps_it_out_of_the_output() {
        let mock = HttpMock::fixed(json!({
            "data": {"id": "tok-9", "name": "app", "accessToken": "mlsn.s3cret"}
        }));
        let file = env_path("save");
        std::fs::write(&file, "APP_ENV=local\n").unwrap();

        let shown = create_saved(
            &mock.client,
            "app",
            "",
            &["email_full".to_string()],
            &file,
            "MAILERSEND_API_KEY",
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "APP_ENV=local\nMAILERSEND_API_KEY=mlsn.s3cret\n"
        );
        assert!(!shown.to_string().contains("s3cret"), "{shown}");
        assert_eq!(shown["data"]["id"], "tok-9");
        assert_eq!(shown["saved_to"], file.display().to_string());
        assert_eq!(shown["env_key"], "MAILERSEND_API_KEY");
        assert_eq!(mock.finish()[0].path(), "/token");
    }

    #[test]
    fn save_to_a_file_that_cannot_be_written_creates_no_token() {
        let mock = HttpMock::fixed(json!({"data": {"id": "tok-9", "accessToken": "mlsn.s3cret"}}));
        let file = env_path("unwritable").join("missing-folder").join(".env");

        let err =
            create_saved(&mock.client, "app", "", &[], &file, "MAILERSEND_API_KEY").unwrap_err();

        assert!(err.to_string().contains("cannot write"), "{err}");
        assert!(mock.finish().is_empty(), "the API must not be called");
    }

    #[test]
    fn a_failed_create_leaves_no_empty_env_file_behind() {
        let mock = HttpMock::scripted(|_| Reply::status(422, json!({"message": "No scopes."})));
        let file = env_path("failed");

        let res = create_saved(&mock.client, "app", "", &[], &file, "MAILERSEND_API_KEY");

        assert!(res.is_err());
        assert!(!file.exists());
        mock.finish();
    }

    #[test]
    fn env_key_needs_save_to() {
        use clap::Parser;
        #[derive(Parser)]
        struct Wrap {
            #[command(flatten)]
            cmd: Cmd,
        }
        let base = ["x", "create", "--name", "a", "--scopes", "email_full"];
        assert!(Wrap::try_parse_from(base).is_ok());
        assert!(Wrap::try_parse_from([&base[..], &["--env-key", "API_KEY"]].concat()).is_err());
        assert!(Wrap::try_parse_from(
            [&base[..], &["--save-to", ".env", "--env-key", "API_KEY"]].concat()
        )
        .is_ok());
    }
}
