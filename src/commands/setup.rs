use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{json, Value};

use crate::api::Client;
use crate::cli::Ctx;
use crate::commands::smtp::{SMTP_HOST, SMTP_PORT};
use crate::config;
use crate::envfile;
use crate::output;
use crate::util::{jpath, jstr, parse_duration};

const MCP_URL: &str = "https://mcp.mailersend.com/mcp";

#[derive(Args)]
#[command(
    long_about = "Commands for the agent setup that starts from the \"Copy prompt\" card in \
the dashboard: report a checklist step, send a test email and add the MailerSend MCP server \
to your coding agent.\n\nSign in first with 'mailersend auth login --setup-code <code>'."
)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Report a setup step to the checklist in the dashboard
    #[command(
        arg_required_else_help = true,
        long_about = "Report a setup step to the checklist in the dashboard.\n\n\
The step names come with the setup instructions. A report that fails is only a warning, \
so the setup can carry on."
    )]
    Step {
        /// step name from the setup instructions, like credentials_saved
        step: String,
        /// in_progress, waiting_for_customer, done, skipped or failed
        #[arg(long, default_value = "done")]
        status: String,
        /// short note for the checklist, like why the step failed
        #[arg(long)]
        detail: Option<String>,
        /// run code of the setup (default: the one saved at sign in)
        #[arg(long)]
        run_code: Option<String>,
    },
    /// Send a test email to your own address
    #[command(
        name = "test-email",
        long_about = "Send a test email to the address of the signed in user and wait for \
the delivery. The recipient cannot be changed.\n\n\
With --env-file the email is sent with the credentials saved in that file, so the test \
proves they work: the API key, or with --smtp the SMTP username and password."
    )]
    TestEmail {
        /// domain to send from, name or ID (required)
        #[arg(long, default_value = "")]
        domain: String,
        /// env file with the saved credentials to send with
        #[arg(long, value_name = "FILE")]
        env_file: Option<PathBuf>,
        /// send through SMTP instead of the API
        #[arg(long, requires = "env_file")]
        smtp: bool,
        /// env variable name of the API key in --env-file
        #[arg(long, default_value = "MAILERSEND_API_KEY", requires = "env_file")]
        env_key: String,
        /// prefix of the SMTP variable names in --env-file
        #[arg(long, default_value = "MAILERSEND_SMTP_", requires = "env_file")]
        env_prefix: String,
        /// how long to wait for the delivery, like 60s or 2m
        #[arg(long, default_value = "60s", value_parser = parse_duration)]
        timeout: Duration,
    },
    /// Print the link to choose a subscription plan
    #[command(
        long_about = "Print the link to the billing page with a plan preselected, for \
the customer to open. The app rounds the quota up to the nearest plan step. Nothing is bought \
and no request is sent."
    )]
    Plan {
        /// plan to preselect
        #[arg(long, value_enum)]
        plan: Plan,
        /// emails a month, rounded up by the app to a plan step
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        quota: u64,
        /// billing interval (default: the billing page's own)
        #[arg(long, value_enum)]
        interval: Option<Interval>,
    },
    /// Add the MailerSend MCP server to your coding agent
    #[command(
        long_about = "Add the MailerSend MCP server to the config of your coding agent. \
The agent is detected from the terminal the command runs in. Codex can't be \
detected, pass --agent codex.\n\n\
Claude Code: .mcp.json, Cursor: .cursor/mcp.json, VS Code: .vscode/mcp.json, \
Codex: .codex/config.toml (Codex reads it only in a trusted project). \
Other servers in the file stay as they are. No credentials are written, the MCP server \
asks you to log in on first use."
    )]
    Mcp {
        /// coding agent to set up (default: detected)
        #[arg(long, value_enum)]
        agent: Option<Agent>,
        /// project folder the config is written to
        #[arg(long, default_value = ".", value_name = "DIR")]
        dir: PathBuf,
    },
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    match cmd.command {
        Sub::Step {
            step: name,
            status,
            detail,
            run_code,
        } => {
            let run_code = run_code
                .filter(|c| !c.is_empty())
                .or_else(|| config::setup_run_code(ctx.profile.as_deref()));
            step(
                ctx,
                ctx.client(),
                run_code.as_deref(),
                &name,
                &status,
                detail.as_deref(),
            )
        }
        Sub::TestEmail {
            domain,
            env_file,
            smtp,
            env_key,
            env_prefix,
            timeout,
        } => test_email(
            ctx,
            &domain,
            env_file.as_deref(),
            smtp,
            &env_key,
            &env_prefix,
            timeout,
        ),
        Sub::Plan {
            plan,
            quota,
            interval,
        } => {
            let url = plan_url(
                &config::setup_billing_url(ctx.profile.as_deref()),
                plan,
                quota,
                interval,
            );
            if ctx.json {
                return output::json(&json!({ "url": url }));
            }
            println!("{url}");
            Ok(())
        }
        Sub::Mcp { agent, dir } => mcp(ctx, agent, &dir),
    }
}

// ---------------------------------------------------------------- step

/// Sends one step to the checklist and returns the whole checklist.
fn report_step(
    client: &Client,
    run_code: Option<&str>,
    step: &str,
    status: &str,
    detail: Option<&str>,
) -> Result<Value> {
    let Some(run_code) = run_code.filter(|c| !c.is_empty()) else {
        bail!(
            "no run code: sign in with 'mailersend auth login --setup-code <code>' or pass \
--run-code"
        );
    };
    let mut body = json!({ "run_code": run_code, "step": step, "status": status });
    if let Some(detail) = detail {
        body["detail"] = json!(detail);
    }
    client.post("/agent-setup/steps", &body)
}

/// A report that fails must never stop the setup, so every failure here is a
/// warning and the command still succeeds.
fn step(
    ctx: &Ctx,
    client: Result<Client>,
    run_code: Option<&str>,
    name: &str,
    status: &str,
    detail: Option<&str>,
) -> Result<()> {
    let reported = client.and_then(|c| report_step(&c, run_code, name, status, detail));
    let body = match reported {
        Ok(body) => body,
        Err(e) => {
            let why = e.to_string();
            output::warn(&format!(
                "Step {name} was not reported: {}. Carry on with the setup.",
                why.trim_end_matches('.')
            ));
            return Ok(());
        }
    };

    if ctx.json {
        return output::json(&body);
    }
    output::success(&format!("Reported {name}: {status}"));
    let rows = checklist_rows(&body);
    if !rows.is_empty() {
        output::table(&["STEP", "STATUS"], &rows);
    }
    Ok(())
}

/// Step and status of every checklist row, from `data` or `data.steps`.
fn checklist_rows(body: &Value) -> Vec<Vec<String>> {
    let data = &body["data"];
    data.as_array()
        .or_else(|| data["steps"].as_array())
        .map(|steps| {
            steps
                .iter()
                .map(|s| {
                    let status = Some(jstr(s, "status"))
                        .filter(|st| !st.is_empty())
                        .unwrap_or_else(|| "waiting".to_string());
                    vec![jstr(s, "step"), status]
                })
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------- plan

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum Plan {
    Hobby,
    Starter,
    Professional,
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum Interval {
    Month,
    Year,
}

/// The billing page with the plan preselected.
fn plan_url(billing_url: &str, plan: Plan, quota: u64, interval: Option<Interval>) -> String {
    fn value(v: &impl ValueEnum) -> String {
        v.to_possible_value()
            .map(|p| p.get_name().to_string())
            .unwrap_or_default()
    }
    let join = if billing_url.contains('?') { '&' } else { '?' };
    let mut url = format!(
        "{billing_url}{join}open=1&plan={}&quota={quota}",
        value(&plan)
    );
    if let Some(interval) = interval {
        url.push_str(&format!("&interval={}", value(&interval)));
    }
    url
}

// ---------------------------------------------------------- test email

const SUBJECT: &str = "Your MailerSend setup works";
const FROM_NAME: &str = "MailerSend";
// Used when the app can't be reached. The app serves the current email at config::setup_test_email_url().
const HTML_TEMPLATE: &str = include_str!("test_email.html");
const TEXT_TEMPLATE: &str = include_str!("test_email.txt");

/// What became of the test email while the command waited.
#[derive(Debug, PartialEq)]
enum Delivery {
    Delivered,
    /// Still on its way after the wait, with the last status seen.
    Pending(String),
}

struct SmtpSettings {
    host: String,
    port: u16,
    username: String,
    password: String,
}

/// The sender on `domain` and the signed in user as the only recipient.
fn sender_and_recipient(client: &Client, domain: &str) -> Result<(String, String)> {
    let to = jpath(&client.get("/user")?, "data.email");
    if to.is_empty() {
        bail!(
            "could not read the email address of the signed in user. The test email needs an \
OAuth login: run 'mailersend auth login'"
        );
    }
    // A name is all the sender needs. An ID has to be looked up.
    let name = if domain.contains('.') {
        domain.to_string()
    } else {
        let name = jpath(&client.get(&format!("/domains/{domain}"))?, "data.name");
        if name.is_empty() {
            bail!("domain {domain:?} has no name");
        }
        name
    };
    Ok((format!("test@{name}"), to))
}

fn sender_domain(from: &str) -> &str {
    from.rsplit('@').next().unwrap_or(from)
}

/// How the test email is sent, named in its content.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Via {
    Api,
    Smtp,
}

impl Via {
    fn name(self) -> &'static str {
        match self {
            Via::Api => "API",
            Via::Smtp => "SMTP",
        }
    }

    fn in_sentence(self) -> &'static str {
        match self {
            Via::Api => "the API",
            Via::Smtp => "SMTP",
        }
    }
}

/// The test email with `{{domain}}`, `{{to}}`, `{{method}}` and
/// `{{method_name}}` still to fill in.
#[derive(Clone, Debug, PartialEq)]
struct EmailContent {
    subject: String,
    from_name: String,
    html: String,
    text: String,
}

impl EmailContent {
    fn builtin() -> Self {
        let app = config::app_base_url();
        let links = |template: &str, escape: fn(&str) -> String| {
            template
                .replace("{{dashboard_url}}", &escape(&format!("{app}/dashboard")))
                .replace("{{activity_url}}", &escape(&format!("{app}/activity")))
        };
        EmailContent {
            subject: SUBJECT.to_string(),
            from_name: FROM_NAME.to_string(),
            html: links(HTML_TEMPLATE, escape_html),
            text: links(TEXT_TEMPLATE, str::to_string),
        }
    }

    /// The email the app serves, so it can change without a CLI release.
    /// The built-in one when the app can't be reached or answers with
    /// something else.
    fn load(url: &str, verbose: bool) -> Self {
        Self::fetch(url).unwrap_or_else(|e| {
            if verbose {
                eprintln!("Using the built-in test email: {e:#}");
            }
            Self::builtin()
        })
    }

    fn fetch(url: &str) -> Result<Self> {
        let body: Value = crate::http::agent(url)
            .get(url)
            .timeout(Duration::from_secs(10))
            .set("Accept", "application/json")
            .set(
                "User-Agent",
                &format!("mailersend-cli/{}", crate::cli::VERSION),
            )
            .call()
            .with_context(|| format!("cannot load the test email from {url}"))?
            .into_json()
            .context("the test email is not JSON")?;
        let field = |name: &str| {
            let value = jstr(&body, name);
            if value.is_empty() {
                bail!("the test email has no {name}");
            }
            Ok(value)
        };
        Ok(EmailContent {
            subject: field("subject")?,
            from_name: field("from_name").unwrap_or_else(|_| FROM_NAME.to_string()),
            html: field("html")?,
            text: field("text")?,
        })
    }

    fn html(&self, from: &str, to: &str, via: Via) -> String {
        fill(&self.html, from, to, via, escape_html)
    }

    fn text(&self, from: &str, to: &str, via: Via) -> String {
        fill(&self.text, from, to, via, str::to_string)
    }
}

fn fill(template: &str, from: &str, to: &str, via: Via, escape: fn(&str) -> String) -> String {
    template
        .replace("{{method_name}}", &escape(via.name()))
        .replace("{{method}}", &escape(via.in_sentence()))
        .replace("{{domain}}", &escape(sender_domain(from)))
        .replace("{{to}}", &escape(to))
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn email_body(content: &EmailContent, from: &str, to: &str) -> Value {
    json!({
        "from": { "email": from, "name": content.from_name },
        "to": [{ "email": to }],
        "subject": content.subject,
        "text": content.text(from, to, Via::Api),
        "html": content.html(from, to, Via::Api),
    })
}

/// Sends through `POST /email` and returns the message id.
fn send_api(client: &Client, body: &Value) -> Result<Option<String>> {
    let resp = client.request_full("POST", "/email", &[], Some(body))?;
    Ok(resp
        .header("x-message-id")
        .filter(|id| !id.is_empty())
        .map(str::to_string))
}

fn api_key(vars: &BTreeMap<String, String>, env_key: &str, file: &Path) -> Result<String> {
    match vars.get(env_key).filter(|v| !v.is_empty()) {
        Some(key) => Ok(key.clone()),
        None => bail!(
            "{env_key} is not set in {}. Create the token with 'mailersend token create \
--save-to {}' first",
            file.display(),
            file.display()
        ),
    }
}

fn smtp_settings(
    vars: &BTreeMap<String, String>,
    prefix: &str,
    file: &Path,
) -> Result<SmtpSettings> {
    let get = |name: &str| {
        vars.get(&format!("{prefix}{name}"))
            .filter(|v| !v.is_empty())
            .cloned()
    };
    let missing: Vec<String> = ["USERNAME", "PASSWORD"]
        .iter()
        .filter(|name| get(name).is_none())
        .map(|name| format!("{prefix}{name}"))
        .collect();
    if !missing.is_empty() {
        bail!(
            "{} not set in {}. Create the SMTP user with 'mailersend smtp create --save-to {}' \
first",
            missing.join(" and "),
            file.display(),
            file.display()
        );
    }
    let port = match get("PORT") {
        Some(p) => p
            .parse()
            .map_err(|_| anyhow!("{prefix}PORT in {} is not a port: {p:?}", file.display()))?,
        None => SMTP_PORT,
    };
    Ok(SmtpSettings {
        host: get("HOST").unwrap_or_else(|| SMTP_HOST.to_string()),
        port,
        username: get("USERNAME").unwrap_or_default(),
        password: get("PASSWORD").unwrap_or_default(),
    })
}

/// STARTTLS is required, like MailerSend requires it.
fn smtp_transport(s: &SmtpSettings) -> Result<lettre::SmtpTransport> {
    use lettre::transport::smtp::authentication::Credentials;
    Ok(lettre::SmtpTransport::starttls_relay(&s.host)
        .with_context(|| format!("cannot set up TLS for {}", s.host))?
        .port(s.port)
        .credentials(Credentials::new(s.username.clone(), s.password.clone()))
        .timeout(Some(Duration::from_secs(30)))
        .build())
}

/// Sends through an SMTP transport and returns the id from the server reply.
fn send_smtp(
    transport: &lettre::SmtpTransport,
    content: &EmailContent,
    from: &str,
    to: &str,
) -> Result<Option<String>> {
    use lettre::message::{Mailbox, MultiPart};
    use lettre::Transport;

    // From its parts, so a name from the app with a comma or a quote can't break the address
    let sender = Mailbox::new(
        Some(content.from_name.clone()),
        from.parse()
            .with_context(|| format!("{from:?} is not an email address"))?,
    );
    let recipient: Mailbox = to
        .parse()
        .with_context(|| format!("{to:?} is not an email address"))?;
    let email = lettre::Message::builder()
        .from(sender)
        .to(recipient)
        .subject(content.subject.as_str())
        .multipart(MultiPart::alternative_plain_html(
            content.text(from, to, Via::Smtp),
            content.html(from, to, Via::Smtp),
        ))
        .context("failed to build the test email")?;

    let response = transport
        .send(&email)
        .map_err(|e| anyhow!("the SMTP server did not take the email: {e}"))?;
    Ok(queued_id(&response.message().collect::<Vec<_>>().join(" ")))
}

/// The id in a `250 Message queued as <id>` reply.
fn queued_id(reply: &str) -> Option<String> {
    let (_, id) = reply.split_once("queued as ")?;
    let id = id.split_whitespace().next()?;
    Some(id.to_string())
}

/// Polls the message until its email is delivered, for at most `limit`.
/// A bounced or rejected email is an error.
fn wait_delivered(
    client: &Client,
    message_id: &str,
    every: Duration,
    limit: Duration,
) -> Result<Delivery> {
    // Statuses that come after the delivery count as delivered.
    const DELIVERED: [&str; 5] = ["delivered", "opened", "clicked", "unsubscribed", "junk"];
    const FAILED: [&str; 4] = ["soft_bounced", "hard_bounced", "rejected", "failed"];

    let start = std::time::Instant::now();
    loop {
        // Right after the send the message may not be there yet.
        let status = client
            .get(&format!("/messages/{message_id}"))
            .map(|body| jstr(&body["data"]["emails"][0], "status"))
            .unwrap_or_default();
        if DELIVERED.contains(&status.as_str()) {
            return Ok(Delivery::Delivered);
        }
        if FAILED.contains(&status.as_str()) {
            bail!(
                "the test email was not delivered, its status is {status}. See 'mailersend \
message get {message_id}'"
            );
        }
        if start.elapsed() >= limit {
            return Ok(Delivery::Pending(status));
        }
        std::thread::sleep(every);
    }
}

fn test_email(
    ctx: &Ctx,
    domain: &str,
    env_file: Option<&Path>,
    smtp: bool,
    env_key: &str,
    env_prefix: &str,
    timeout: Duration,
) -> Result<()> {
    let client = ctx.client()?;
    let domain = crate::prompt::require_arg(domain, "domain", "Domain name or ID")?;
    let (from, to) = sender_and_recipient(&client, &domain)?;
    let content = EmailContent::load(&config::setup_test_email_url(), ctx.verbose);

    let vars = env_file.map(envfile::read).transpose()?;
    let (via, message_id) = match (env_file, &vars) {
        (Some(file), Some(vars)) if smtp => {
            let settings = smtp_settings(vars, env_prefix, file)?;
            let id = send_smtp(&smtp_transport(&settings)?, &content, &from, &to)?;
            (
                format!("SMTP with the credentials in {}", file.display()),
                id,
            )
        }
        (Some(file), Some(vars)) => {
            let saved = Client::new(api_key(vars, env_key, file)?, ctx.verbose);
            let id = send_api(&saved, &email_body(&content, &from, &to))?;
            (
                format!("the API with {env_key} from {}", file.display()),
                id,
            )
        }
        _ => (
            "the API with the CLI login".to_string(),
            send_api(&client, &email_body(&content, &from, &to))?,
        ),
    };

    eprintln!("Test email sent to {to} through {via}. Waiting for the delivery...");
    let delivery = match &message_id {
        Some(id) => wait_delivered(&client, id, Duration::from_secs(3), timeout)?,
        None => Delivery::Pending(String::new()),
    };

    if ctx.json {
        return output::json(&json!({
            "from": from,
            "to": to,
            "message_id": message_id,
            "delivered": delivery == Delivery::Delivered,
            "status": match &delivery {
                Delivery::Delivered => "delivered",
                Delivery::Pending(status) => status,
            },
        }));
    }
    match delivery {
        Delivery::Delivered => output::success(&format!("Test email delivered to {to}.")),
        Delivery::Pending(status) => {
            let seen = if status.is_empty() {
                String::new()
            } else {
                format!(" Its status is {status}.")
            };
            let check = match &message_id {
                Some(id) => format!(" Check it with 'mailersend message get {id}'."),
                None => String::new(),
            };
            output::warn(&format!(
                "Test email was sent to {to}, but the delivery is not confirmed yet.{seen}{check}"
            ));
        }
    }
    Ok(())
}

// ----------------------------------------------------------------- mcp

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub(crate) enum Agent {
    #[value(name = "claude-code")]
    ClaudeCode,
    Cursor,
    #[value(name = "vscode")]
    VsCode,
    Codex,
}

impl Agent {
    /// The name `--agent` takes, f.e. `claude-code`.
    pub(crate) fn name(self) -> String {
        self.to_possible_value()
            .map(|v| v.get_name().to_string())
            .unwrap_or_default()
    }

    fn label(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "Claude Code",
            Agent::Cursor => "Cursor",
            Agent::VsCode => "VS Code",
            Agent::Codex => "Codex",
        }
    }
}

/// The agent the command runs in, from the env variables agents set in their
/// terminals. An agent wins over the editor it runs in.
pub(crate) fn detect_agent(env: impl Fn(&str) -> Option<String>) -> Option<Agent> {
    let set = |key: &str| env(key).is_some_and(|v| !v.is_empty());
    if set("CLAUDECODE") {
        Some(Agent::ClaudeCode)
    } else if set("CURSOR_AGENT") || set("CURSOR_TRACE_ID") {
        Some(Agent::Cursor)
    } else if env("TERM_PROGRAM").as_deref() == Some("vscode") {
        // Cursor sets this too, so it is checked last.
        Some(Agent::VsCode)
    } else {
        None
    }
}

/// Where an agent with a JSON config reads its project MCP servers from: the
/// file, the key the servers sit under, and the entry for a remote HTTP server.
fn mcp_entry(agent: Agent) -> Option<(PathBuf, &'static str, Value)> {
    Some(match agent {
        Agent::ClaudeCode => (
            PathBuf::from(".mcp.json"),
            "mcpServers",
            json!({ "type": "http", "url": MCP_URL }),
        ),
        Agent::Cursor => (
            Path::new(".cursor").join("mcp.json"),
            "mcpServers",
            json!({ "url": MCP_URL }),
        ),
        Agent::VsCode => (
            Path::new(".vscode").join("mcp.json"),
            "servers",
            json!({ "type": "http", "url": MCP_URL }),
        ),
        Agent::Codex => return None,
    })
}

/// Adds the MailerSend server to the agent's MCP config in `dir` and returns
/// the file. Other servers in the file stay as they are.
fn install_mcp(dir: &Path, agent: Agent) -> Result<PathBuf> {
    let in_dir = |relative: PathBuf| {
        if dir == Path::new(".") {
            relative
        } else {
            dir.join(relative)
        }
    };
    match mcp_entry(agent) {
        Some((relative, key, entry)) => install_json_mcp(in_dir(relative), key, entry),
        None => install_codex_mcp(in_dir(Path::new(".codex").join("config.toml"))),
    }
}

fn install_json_mcp(file: PathBuf, key: &str, entry: Value) -> Result<PathBuf> {
    let by_hand = || format!("Add it by hand under {key:?}: \"mailersend\": {entry}");

    let mut root = match std::fs::read_to_string(&file) {
        Ok(text) if text.trim().is_empty() => json!({}),
        Ok(text) => serde_json::from_str(&text).map_err(|e| {
            anyhow!(
                "{} is not plain JSON ({e}), so it was not changed. {}",
                file.display(),
                by_hand()
            )
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
    };

    let servers = root
        .as_object_mut()
        .map(|obj| obj.entry(key).or_insert_with(|| json!({})))
        .and_then(Value::as_object_mut);
    let Some(servers) = servers else {
        bail!(
            "{} does not have the usual shape, so it was not changed. {}",
            file.display(),
            by_hand()
        );
    };
    servers.insert("mailersend".to_string(), entry.clone());

    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(&root)? + "\n";
    std::fs::write(&file, text).with_context(|| format!("cannot write {}", file.display()))?;
    Ok(file)
}

/// Appends the MailerSend table to Codex's TOML config. A file that already
/// has the table is left alone when it points at the MailerSend URL.
fn install_codex_mcp(file: PathBuf) -> Result<PathBuf> {
    const TABLE: &str = "[mcp_servers.mailersend]";
    let url_line = format!("url = \"{MCP_URL}\"");
    let by_hand = || format!("Add it by hand:\n{TABLE}\n{url_line}");

    let mut text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
    };
    if text.lines().any(|line| line.trim() == TABLE) {
        if text.lines().any(|line| line.trim() == url_line) {
            return Ok(file);
        }
        bail!(
            "{} already has {TABLE} with another URL, so it was not changed. {}",
            file.display(),
            by_hand()
        );
    }

    if !text.is_empty() {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
    }
    text.push_str(&format!("{TABLE}\n{url_line}\n"));

    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    std::fs::write(&file, text).with_context(|| format!("cannot write {}", file.display()))?;
    Ok(file)
}

fn mcp(ctx: &Ctx, agent: Option<Agent>, dir: &Path) -> Result<()> {
    let Some(agent) = agent.or_else(|| detect_agent(|key| std::env::var(key).ok())) else {
        bail!(
            "could not detect the coding agent. Pass --agent with one of: claude-code, cursor, \
vscode, codex. Another agent can add the remote HTTP MCP server {MCP_URL} its own way"
        );
    };
    let file = install_mcp(dir, agent)?;

    if ctx.json {
        return output::json(&json!({
            "agent": agent.label(),
            "file": file.display().to_string(),
            "url": MCP_URL,
        }));
    }
    let trust = if agent == Agent::Codex {
        " Codex reads it only in a trusted project."
    } else {
        ""
    };
    output::success(&format!(
        "MailerSend MCP added for {} in {}. It asks you to log in on first use.{trust}",
        agent.label(),
        file.display()
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ctx, Mock, Reply};
    use clap::Parser;
    use std::io::{BufRead, BufReader, Write};

    #[derive(Parser)]
    struct Wrap {
        #[command(flatten)]
        cmd: Cmd,
    }

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ms-cli-setup-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // ------------------------------------------------------------ step

    #[test]
    fn step_report_carries_the_run_code_step_and_status() {
        let mock = Mock::fixed(json!({"data": []}));

        report_step(
            &mock.client,
            Some("msr_run"),
            "credentials_saved",
            "done",
            None,
        )
        .unwrap();

        let reqs = mock.finish();
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].path(), "/agent-setup/steps");
        assert_eq!(
            reqs[0].json(),
            json!({"run_code": "msr_run", "step": "credentials_saved", "status": "done"})
        );
    }

    #[test]
    fn step_report_sends_the_detail_when_given() {
        let mock = Mock::fixed(json!({"data": []}));

        report_step(
            &mock.client,
            Some("msr_run"),
            "domain_verified",
            "waiting_for_customer",
            Some("SPF is missing"),
        )
        .unwrap();

        assert_eq!(mock.finish()[0].json()["detail"], "SPF is missing");
    }

    #[test]
    fn step_report_without_a_run_code_calls_nothing() {
        let mock = Mock::fixed(json!({"data": []}));

        let err = report_step(&mock.client, None, "app_read", "done", None).unwrap_err();

        assert!(err.to_string().contains("--run-code"), "{err}");
        assert!(mock.finish().is_empty());
    }

    #[test]
    fn a_report_the_server_refuses_does_not_fail_the_command() {
        let mock = Mock::scripted(|_| {
            Reply::status(
                410,
                json!({"error": "agent_setup_ended", "message": "This setup has ended."}),
            )
        });

        let res = step(
            &ctx(false),
            Ok(mock.client.clone()),
            Some("msr_run"),
            "app_read",
            "done",
            None,
        );

        assert!(res.is_ok());
        assert_eq!(mock.finish().len(), 1, "a report is not repeated");
    }

    #[test]
    fn a_report_without_a_login_does_not_fail_the_command() {
        let res = step(
            &ctx(false),
            Err(anyhow!("no token found")),
            Some("msr_run"),
            "app_read",
            "done",
            None,
        );

        assert!(res.is_ok());
    }

    #[test]
    fn checklist_rows_read_both_response_shapes() {
        let steps = json!([
            {"step": "signed_in", "status": "done"},
            {"step": "domain_verified", "status": "waiting_for_customer"}
        ]);
        let want = vec![
            vec!["signed_in".to_string(), "done".to_string()],
            vec![
                "domain_verified".to_string(),
                "waiting_for_customer".to_string(),
            ],
        ];

        assert_eq!(checklist_rows(&json!({"data": steps.clone()})), want);
        assert_eq!(checklist_rows(&json!({"data": {"steps": steps}})), want);
        assert!(checklist_rows(&json!({})).is_empty());
    }

    // The server lists every step, with a null status until someone reports it.
    #[test]
    fn checklist_shows_waiting_for_steps_nobody_reported() {
        let body = json!({"data": {"steps": [
            {"step": "templates_created", "status": null},
            {"step": "mcp_installed"}
        ]}});

        let statuses: Vec<String> = checklist_rows(&body)
            .into_iter()
            .map(|r| r[1].clone())
            .collect();

        assert_eq!(statuses, ["waiting", "waiting"]);
    }

    // ------------------------------------------------------ test email

    #[test]
    fn test_email_goes_from_the_domain_to_the_signed_in_user() {
        let mock = Mock::start(|path| match path {
            "/user" => json!({"data": {"email": "owner@example.com"}}),
            _ => json!({"data": {"id": "dom-1", "name": "trial-abc.mlsender.net"}}),
        });

        let by_name = sender_and_recipient(&mock.client, "example.com").unwrap();
        let by_id = sender_and_recipient(&mock.client, "dom-1").unwrap();

        assert_eq!(
            by_name,
            ("test@example.com".into(), "owner@example.com".into())
        );
        assert_eq!(
            by_id,
            (
                "test@trial-abc.mlsender.net".into(),
                "owner@example.com".into()
            )
        );
        let paths: Vec<String> = mock.finish().iter().map(|r| r.path().to_string()).collect();
        assert_eq!(paths, ["/user", "/user", "/domains/dom-1"]);
    }

    #[test]
    fn test_email_needs_a_user_with_an_address() {
        let mock = Mock::fixed(json!({"data": {}}));

        let err = sender_and_recipient(&mock.client, "example.com").unwrap_err();

        assert!(err.to_string().contains("auth login"), "{err}");
        mock.finish();
    }

    #[test]
    fn test_email_has_no_flag_for_another_recipient() {
        let base = ["x", "test-email", "--domain", "example.com"];
        assert!(Wrap::try_parse_from(base).is_ok());
        for flag in ["--to", "--cc", "--bcc"] {
            let args = [&base[..], &[flag, "someone@else.test"]].concat();
            assert!(Wrap::try_parse_from(args).is_err(), "{flag}");
        }
    }

    #[test]
    fn smtp_needs_the_env_file_with_the_credentials() {
        let base = ["x", "test-email", "--domain", "example.com", "--smtp"];
        assert!(Wrap::try_parse_from(base).is_err());
        assert!(Wrap::try_parse_from([&base[..], &["--env-file", ".env"]].concat()).is_ok());
    }

    #[test]
    fn email_body_has_one_recipient_and_both_parts() {
        let body = email_body(
            &EmailContent::builtin(),
            "test@example.com",
            "owner@example.com",
        );

        assert_eq!(body["from"]["email"], "test@example.com");
        assert_eq!(body["to"], json!([{"email": "owner@example.com"}]));
        assert_eq!(body["subject"], SUBJECT);
        assert_eq!(body["from"]["name"], FROM_NAME);
        assert!(body["text"].as_str().unwrap().contains("example.com"));
        assert!(body["html"].as_str().unwrap().contains("example.com"));
    }

    #[test]
    fn test_email_names_the_domain_and_how_it_was_sent() {
        let content = EmailContent::builtin();
        let html = content.html("test@example.com", "owner@example.com", Via::Smtp);
        let text = content.text("test@example.com", "owner@example.com", Via::Api);

        assert!(!html.contains("{{"), "a placeholder is left in the html");
        assert!(!text.contains("{{"), "a placeholder is left in the text");
        assert!(html.contains("through SMTP"));
        assert!(html.contains(">example.com<"));
        assert!(html.contains(">owner@example.com<"));
        assert!(html.contains("/dashboard\""));
        assert!(text.contains("through the API"));
        assert!(text.contains("Sent from: example.com"));
    }

    #[test]
    fn test_email_escapes_what_it_puts_in_the_html() {
        let html =
            EmailContent::builtin().html("test@example.com", "a<b>\"c&d@example.com", Via::Api);

        assert!(html.contains("a&lt;b&gt;&quot;c&amp;d@example.com"));
    }

    #[test]
    fn test_email_comes_from_the_app() {
        let mock = Mock::fixed(json!({
            "subject": "From the app",
            "from_name": "MailerSend team",
            "html": "<p>{{domain}} through {{method}} to {{to}}</p>",
            "text": "{{domain}} with {{method_name}}",
        }));
        let url = format!("{}/agent-setup/test-email", mock.base);

        let content = EmailContent::load(&url, false);

        assert_eq!(content.subject, "From the app");
        assert_eq!(content.from_name, "MailerSend team");
        assert_eq!(
            content.html("test@example.com", "a&b@example.com", Via::Smtp),
            "<p>example.com through SMTP to a&amp;b@example.com</p>"
        );
        assert_eq!(
            content.text("test@example.com", "owner@example.com", Via::Api),
            "example.com with API"
        );
        let reqs = mock.finish();
        assert_eq!(
            (reqs[0].method.as_str(), reqs[0].path()),
            ("GET", "/agent-setup/test-email")
        );
    }

    #[test]
    fn test_email_is_the_built_in_one_when_the_app_has_none() {
        let unreachable = EmailContent::load("http://127.0.0.1:1/agent-setup/test-email", false);
        let mock = Mock::scripted(|_| Reply::status(404, json!({"message": "Not Found"})));
        let missing = EmailContent::load(&format!("{}/agent-setup/test-email", mock.base), false);
        let empty = Mock::fixed(json!({"subject": "Only a subject"}));
        let incomplete = EmailContent::load(&format!("{}/x", empty.base), false);

        assert_eq!(unreachable, EmailContent::builtin());
        assert_eq!(missing, EmailContent::builtin());
        assert_eq!(incomplete, EmailContent::builtin());
        mock.finish();
        empty.finish();
    }

    #[test]
    fn send_api_returns_the_message_id_header() {
        let mock =
            Mock::scripted(|_| Reply::status(202, json!({})).header("x-message-id", "msg-123"));

        let id = send_api(
            &mock.client,
            &email_body(&EmailContent::builtin(), "a@example.com", "b@example.com"),
        )
        .unwrap();

        assert_eq!(id.as_deref(), Some("msg-123"));
        let reqs = mock.finish();
        assert_eq!(
            (reqs[0].method.as_str(), reqs[0].path()),
            ("POST", "/email")
        );
    }

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn api_key_comes_from_the_env_file_or_the_error_names_it() {
        let file = Path::new(".env");
        let v = vars(&[("MAILERSEND_API_KEY", "mlsn.abc"), ("EMPTY", "")]);

        assert_eq!(api_key(&v, "MAILERSEND_API_KEY", file).unwrap(), "mlsn.abc");
        for missing in ["OTHER_KEY", "EMPTY"] {
            let err = api_key(&v, missing, file).unwrap_err().to_string();
            assert!(err.contains(missing) && err.contains(".env"), "{err}");
        }
    }

    #[test]
    fn smtp_settings_come_from_the_env_file_with_defaults_for_host_and_port() {
        let file = Path::new(".env");
        let full = vars(&[
            ("MAIL_HOST", "smtp.example.test"),
            ("MAIL_PORT", "2525"),
            ("MAIL_USERNAME", "MS_user@example.com"),
            ("MAIL_PASSWORD", "mssp.s3cret"),
        ]);
        let s = smtp_settings(&full, "MAIL_", file).unwrap();
        assert_eq!((s.host.as_str(), s.port), ("smtp.example.test", 2525));
        assert_eq!(s.username, "MS_user@example.com");
        assert_eq!(s.password, "mssp.s3cret");

        let minimal = vars(&[("MAIL_USERNAME", "u"), ("MAIL_PASSWORD", "p")]);
        let s = smtp_settings(&minimal, "MAIL_", file).unwrap();
        assert_eq!((s.host.as_str(), s.port), (SMTP_HOST, SMTP_PORT));
    }

    #[test]
    fn smtp_settings_name_the_variables_that_are_missing() {
        let v = vars(&[
            ("MAIL_USERNAME", "u"),
            ("MAIL_PASSWORD", "p"),
            ("MAIL_PORT", "abc"),
        ]);

        let no_password =
            smtp_settings(&vars(&[("MAIL_USERNAME", "u")]), "MAIL_", Path::new(".env"))
                .err()
                .expect("error")
                .to_string();
        let bad_port = smtp_settings(&v, "MAIL_", Path::new(".env"))
            .err()
            .expect("error")
            .to_string();

        assert!(no_password.contains("MAIL_PASSWORD"), "{no_password}");
        assert!(!no_password.contains("MAIL_USERNAME"), "{no_password}");
        assert!(bad_port.contains("MAIL_PORT"), "{bad_port}");
    }

    #[test]
    fn queued_id_reads_the_smtp_reply() {
        assert_eq!(
            queued_id("Message queued as 61eec2dc16ae8b627a4b87e7").as_deref(),
            Some("61eec2dc16ae8b627a4b87e7")
        );
        assert_eq!(queued_id("OK"), None);
        assert_eq!(queued_id("Message queued as "), None);
    }

    /// A one-connection SMTP server without TLS. Returns its port and the
    /// lines the client sent.
    fn fake_smtp() -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut out = stream.try_clone().unwrap();
            let mut lines = Vec::new();
            let mut in_data = false;
            out.write_all(b"220 fake ESMTP\r\n").unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                lines.push(line.clone());
                let reply: &[u8] = if in_data {
                    if line != "." {
                        continue;
                    }
                    in_data = false;
                    b"250 Message queued as 61eec2dc16ae8b627a4b87e7\r\n"
                } else if line.starts_with("EHLO") {
                    b"250-fake\r\n250 8BITMIME\r\n"
                } else if line == "DATA" {
                    in_data = true;
                    b"354 go ahead\r\n"
                } else if line == "QUIT" {
                    let _ = out.write_all(b"221 bye\r\n");
                    break;
                } else {
                    b"250 OK\r\n"
                };
                out.write_all(reply).unwrap();
            }
            lines
        });
        (port, handle)
    }

    #[test]
    fn send_smtp_hands_the_email_to_the_server_and_returns_its_id() {
        let (port, server) = fake_smtp();
        let transport = lettre::SmtpTransport::builder_dangerous("127.0.0.1")
            .port(port)
            .build();

        let id = send_smtp(
            &transport,
            &EmailContent::builtin(),
            "test@example.com",
            "owner@example.com",
        )
        .unwrap();
        drop(transport);

        assert_eq!(id.as_deref(), Some("61eec2dc16ae8b627a4b87e7"));
        let lines = server.join().unwrap();
        assert!(
            lines.iter().any(|l| l == "MAIL FROM:<test@example.com>"),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l == "RCPT TO:<owner@example.com>"),
            "{lines:?}"
        );
        assert_eq!(lines.iter().filter(|l| l.starts_with("RCPT TO")).count(), 1);
        assert!(
            lines.iter().any(|l| l == &format!("Subject: {SUBJECT}")),
            "{lines:?}"
        );
    }

    #[test]
    fn send_smtp_takes_any_sender_name_from_the_app() {
        let (port, server) = fake_smtp();
        let transport = lettre::SmtpTransport::builder_dangerous("127.0.0.1")
            .port(port)
            .build();
        let content = EmailContent {
            from_name: "MailerSend, \"Setup\" <team>".to_string(),
            ..EmailContent::builtin()
        };

        send_smtp(
            &transport,
            &content,
            "test@example.com",
            "owner@example.com",
        )
        .unwrap();
        drop(transport);

        let lines = server.join().unwrap();
        assert!(
            lines.iter().any(|l| l == "MAIL FROM:<test@example.com>"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("From: ") && l.ends_with("<test@example.com>")),
            "{lines:?}"
        );
    }

    fn status_mock(statuses: &'static [&'static str]) -> Mock {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        Mock::scripted(move |_| {
            let n = calls.fetch_add(1, Ordering::SeqCst).min(statuses.len() - 1);
            match statuses[n] {
                "404" => Reply::status(404, json!({"message": "Not found"})),
                status => {
                    Reply::json(json!({"data": {"id": "msg-1", "emails": [{"status": status}]}}))
                }
            }
        })
    }

    const MS: Duration = Duration::from_millis(1);
    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn wait_delivered_polls_until_the_email_is_delivered() {
        let mock = status_mock(&["404", "queued", "sent", "delivered"]);

        let got = wait_delivered(&mock.client, "msg-1", MS, MINUTE).unwrap();

        assert_eq!(got, Delivery::Delivered);
        let reqs = mock.finish();
        assert_eq!(reqs.len(), 4);
        assert!(reqs.iter().all(|r| r.path() == "/messages/msg-1"));
    }

    #[test]
    fn an_opened_email_counts_as_delivered() {
        let mock = status_mock(&["opened"]);

        assert_eq!(
            wait_delivered(&mock.client, "msg-1", MS, MINUTE).unwrap(),
            Delivery::Delivered
        );
        mock.finish();
    }

    #[test]
    fn a_bounced_email_fails_with_its_status() {
        let mock = status_mock(&["sent", "hard_bounced"]);

        let err = wait_delivered(&mock.client, "msg-1", MS, MINUTE).unwrap_err();

        assert!(err.to_string().contains("hard_bounced"), "{err}");
        mock.finish();
    }

    #[test]
    fn an_email_still_on_its_way_after_the_wait_is_pending() {
        let mock = status_mock(&["sent"]);

        let got = wait_delivered(&mock.client, "msg-1", MS, Duration::ZERO).unwrap();

        assert_eq!(got, Delivery::Pending("sent".into()));
        assert_eq!(mock.finish().len(), 1);
    }

    // ------------------------------------------------------------- mcp

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn detect_agent_prefers_the_agent_over_the_editor_it_runs_in() {
        let claude_in_cursor = env_of(&[
            ("CLAUDECODE", "1"),
            ("CURSOR_TRACE_ID", "abc"),
            ("TERM_PROGRAM", "vscode"),
        ]);
        let cursor = env_of(&[("CURSOR_TRACE_ID", "abc"), ("TERM_PROGRAM", "vscode")]);
        let cursor_agent = env_of(&[("CURSOR_AGENT", "1")]);
        let vscode = env_of(&[("TERM_PROGRAM", "vscode")]);
        let plain = env_of(&[("TERM_PROGRAM", "iTerm.app"), ("CLAUDECODE", "")]);

        assert_eq!(detect_agent(claude_in_cursor), Some(Agent::ClaudeCode));
        assert_eq!(detect_agent(cursor), Some(Agent::Cursor));
        assert_eq!(detect_agent(cursor_agent), Some(Agent::Cursor));
        assert_eq!(detect_agent(vscode), Some(Agent::VsCode));
        assert_eq!(detect_agent(plain), None);
    }

    #[test]
    fn agent_names_match_the_agent_option() {
        assert_eq!(Agent::ClaudeCode.name(), "claude-code");
        assert_eq!(Agent::Cursor.name(), "cursor");
        assert_eq!(Agent::VsCode.name(), "vscode");
        assert_eq!(Agent::Codex.name(), "codex");
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn install_writes_the_config_each_agent_reads() {
        let dir = tmp_dir("mcp-new");

        let claude = install_mcp(&dir, Agent::ClaudeCode).unwrap();
        let cursor = install_mcp(&dir, Agent::Cursor).unwrap();
        let vscode = install_mcp(&dir, Agent::VsCode).unwrap();

        assert_eq!(claude, dir.join(".mcp.json"));
        assert_eq!(
            read_json(&claude),
            json!({"mcpServers": {"mailersend": {"type": "http", "url": MCP_URL}}})
        );
        assert_eq!(cursor, dir.join(".cursor").join("mcp.json"));
        assert_eq!(
            read_json(&cursor),
            json!({"mcpServers": {"mailersend": {"url": MCP_URL}}})
        );
        assert_eq!(vscode, dir.join(".vscode").join("mcp.json"));
        assert_eq!(
            read_json(&vscode),
            json!({"servers": {"mailersend": {"type": "http", "url": MCP_URL}}})
        );
    }

    #[test]
    fn install_appends_the_server_to_the_codex_config_once() {
        let dir = tmp_dir("mcp-codex");
        let file = dir.join(".codex").join("config.toml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            "model = \"gpt-5\"\n[mcp_servers.sentry]\nurl = \"https://mcp.sentry.dev/mcp\"",
        )
        .unwrap();

        assert_eq!(install_mcp(&dir, Agent::Codex).unwrap(), file);
        install_mcp(&dir, Agent::Codex).unwrap();

        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!(
                "model = \"gpt-5\"\n[mcp_servers.sentry]\nurl = \"https://mcp.sentry.dev/mcp\"\n\n\
[mcp_servers.mailersend]\nurl = \"{MCP_URL}\"\n"
            )
        );
    }

    #[test]
    fn install_creates_the_codex_config_and_leaves_another_mailersend_url_alone() {
        let fresh = tmp_dir("mcp-codex-new");
        let file = install_mcp(&fresh, Agent::Codex).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("[mcp_servers.mailersend]\nurl = \"{MCP_URL}\"\n")
        );

        let other = tmp_dir("mcp-codex-other");
        let file = other.join(".codex").join("config.toml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let text = "[mcp_servers.mailersend]\nurl = \"http://localhost:8787/mcp\"\n";
        std::fs::write(&file, text).unwrap();

        let err = install_mcp(&other, Agent::Codex).unwrap_err().to_string();

        assert!(
            err.contains("another URL") && err.contains(MCP_URL),
            "{err}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }

    #[test]
    fn install_keeps_the_other_servers_and_replaces_an_old_entry() {
        let dir = tmp_dir("mcp-merge");
        std::fs::write(
            dir.join(".mcp.json"),
            r#"{"mcpServers": {"sentry": {"type": "http", "url": "https://mcp.sentry.dev/mcp"},
                               "mailersend": {"command": "old"}},
                "other": true}"#,
        )
        .unwrap();

        let file = install_mcp(&dir, Agent::ClaudeCode).unwrap();

        assert_eq!(
            read_json(&file),
            json!({
                "mcpServers": {
                    "sentry": {"type": "http", "url": "https://mcp.sentry.dev/mcp"},
                    "mailersend": {"type": "http", "url": MCP_URL}
                },
                "other": true
            })
        );
    }

    #[test]
    fn install_does_not_touch_a_file_it_cannot_read_as_json() {
        let dir = tmp_dir("mcp-broken");
        std::fs::create_dir_all(dir.join(".vscode")).unwrap();
        let file = dir.join(".vscode").join("mcp.json");
        let with_comments = "{\n  // my servers\n  \"servers\": {}\n}\n";
        std::fs::write(&file, with_comments).unwrap();

        let err = install_mcp(&dir, Agent::VsCode).unwrap_err().to_string();

        assert_eq!(std::fs::read_to_string(&file).unwrap(), with_comments);
        // The error carries what to add by hand.
        assert!(err.contains(MCP_URL) && err.contains("servers"), "{err}");
    }

    #[test]
    fn mcp_without_an_agent_lists_the_choices() {
        let dir = tmp_dir("mcp-none");
        let res = {
            let _guard = crate::api::ENV_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let saved: Vec<_> = [
                "CLAUDECODE",
                "CURSOR_AGENT",
                "CURSOR_TRACE_ID",
                "TERM_PROGRAM",
            ]
            .into_iter()
            .map(|k| (k, std::env::var_os(k)))
            .collect();
            for (k, _) in &saved {
                std::env::remove_var(k);
            }
            let res = mcp(&ctx(false), None, &dir);
            for (k, v) in saved {
                if let Some(v) = v {
                    std::env::set_var(k, v);
                }
            }
            res
        };
        let err = res.unwrap_err().to_string();
        assert!(err.contains("--agent"), "{err}");
        for choice in ["claude-code", "cursor", "vscode", "codex", MCP_URL] {
            assert!(err.contains(choice), "{err}");
        }
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
    }

    // ------------------------------------------------------------ plan

    #[test]
    fn plan_url_preselects_the_plan_quota_and_interval() {
        let base = "https://app.example.test/billing";

        assert_eq!(
            plan_url(base, Plan::Starter, 50000, Some(Interval::Year)),
            "https://app.example.test/billing?open=1&plan=starter&quota=50000&interval=year"
        );
        assert_eq!(
            plan_url(base, Plan::Hobby, 3000, None),
            "https://app.example.test/billing?open=1&plan=hobby&quota=3000"
        );
        assert_eq!(
            plan_url(
                "https://app.example.test/billing?ref=cli",
                Plan::Professional,
                1,
                None
            ),
            "https://app.example.test/billing?ref=cli&open=1&plan=professional&quota=1"
        );
    }

    #[test]
    fn plan_takes_only_known_plans_intervals_and_a_positive_quota() {
        let parse = |args: &[&str]| Wrap::try_parse_from([&["x", "plan"][..], args].concat());

        assert!(parse(&["--plan", "starter", "--quota", "50000"]).is_ok());
        assert!(parse(&[
            "--plan",
            "starter",
            "--quota",
            "50000",
            "--interval",
            "month"
        ])
        .is_ok());
        assert!(parse(&["--plan", "free", "--quota", "500"]).is_err());
        assert!(parse(&["--plan", "starter", "--quota", "0"]).is_err());
        assert!(parse(&["--plan", "starter", "--quota", "-5"]).is_err());
        assert!(parse(&["--plan", "starter", "--quota", "500", "--interval", "week"]).is_err());
        assert!(parse(&["--plan", "starter"]).is_err(), "quota is required");
    }
}
