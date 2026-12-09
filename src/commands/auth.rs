use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use clap::{Args, Subcommand};
use rand::RngCore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::api::Client;
use crate::cli::Ctx;
use crate::config;
use crate::output;
use crate::prompt;
use crate::util::{jint, jpath, jstr};

const SIGN_IN_CODE_GRANT: &str = "urn:mailersend:params:oauth:grant-type:sign_in_code";
const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

#[derive(Args)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Log in to MailerSend
    #[command(long_about = "Authenticate via API token or OAuth browser flow.\n\n\
With --method device, sign in on a machine without a browser: the CLI prints a link and a \
code, and waits until someone approves the sign in in a browser anywhere.\n\n\
With --setup-code, sign in with the one-time code from the \"Copy prompt\" card in the \
dashboard and print the next setup steps. The code works once and expires in 10 minutes. \
When this machine can't be matched with the browser that copied the prompt, the sign in \
needs the same browser approval as --method device, and the command waits for it.")]
    Login {
        /// auth method: oauth, device or token
        #[arg(long, default_value = "")]
        method: String,
        /// API token (for token method)
        #[arg(long, default_value = "")]
        token: String,
        /// one-time setup code from the dashboard prompt (mss_...)
        #[arg(long, default_value = "", conflicts_with_all = ["method", "token"])]
        setup_code: String,
    },
    /// Log out and remove stored credentials
    Logout,
    /// Show current authentication status
    Status,
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    match cmd.command {
        Sub::Login {
            method,
            token,
            setup_code,
        } => {
            if setup_code.is_empty() {
                login(ctx, method, token)
            } else {
                let agent = crate::commands::setup::detect_agent(|key| std::env::var(key).ok())
                    .map(|agent| agent.name());
                setup_login_with(ctx, &setup_code, agent.as_deref(), |run_code| {
                    device_login(run_code, Duration::from_secs(1))
                })
            }
        }
        Sub::Logout => logout(ctx),
        Sub::Status => status(ctx),
    }
}

fn login(ctx: &Ctx, mut method: String, mut token: String) -> Result<()> {
    if method.is_empty() && prompt::is_interactive() {
        method = prompt::select_labeled(
            "Authentication method",
            vec![
                "OAuth (Recommended)".to_string(),
                "OAuth with a code, for a machine without a browser".to_string(),
                "API Token (less secure)".to_string(),
            ],
            vec![
                "oauth".to_string(),
                "device".to_string(),
                "token".to_string(),
            ],
        )?;
    }
    if method.is_empty() {
        method = "oauth".to_string();
    }

    let prof_name = profile_name(ctx);

    let mut cfg = config::load()?;

    match method.as_str() {
        "token" => {
            if token.is_empty() {
                if !prompt::is_interactive() {
                    bail!("--token is required in non-interactive mode");
                }
                token = prompt::input("API Token", "mlsn_...")?;
            }
            if token.is_empty() {
                bail!("token cannot be empty");
            }
            cfg.profiles.insert(
                prof_name.clone(),
                config::Profile {
                    api_token: Some(token),
                    ..Default::default()
                },
            );
        }
        "oauth" => {
            let prof = oauth_browser_flow().map_err(|e| anyhow!("OAuth login failed: {e:#}"))?;
            cfg.profiles.insert(prof_name.clone(), prof);
        }
        "device" => {
            let prof = device_login(None, Duration::from_secs(1))
                .map_err(|e| anyhow!("sign in failed: {e:#}"))?;
            cfg.profiles.insert(prof_name.clone(), prof);
        }
        other => bail!("unknown auth method: {other} (use 'oauth', 'device' or 'token')"),
    }

    cfg.active_profile = prof_name.clone();
    config::save(&cfg)?;

    output::success(&format!("Logged in successfully. Profile: {prof_name}"));
    Ok(())
}

fn logout(ctx: &Ctx) -> Result<()> {
    let mut cfg = config::load()?;

    let name = ctx
        .profile
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if cfg.active_profile.is_empty() {
                "default".to_string()
            } else {
                cfg.active_profile.clone()
            }
        });

    if !cfg.profiles.contains_key(&name) {
        bail!("profile {name:?} not found");
    }

    cfg.profiles.remove(&name);
    if cfg.active_profile == name {
        cfg.active_profile = cfg.profiles.keys().next().cloned().unwrap_or_default();
    }

    config::save(&cfg)?;

    output::success(&format!("Logged out from profile: {name}"));
    Ok(())
}

fn status(ctx: &Ctx) -> Result<()> {
    let cfg = config::load()?;

    let name = match ctx.profile.clone().filter(|s| !s.is_empty()) {
        Some(n) => n,
        None => match config::active_profile(&cfg) {
            Ok((n, _)) => n,
            Err(_) => {
                output::error("Not logged in. Run 'mailersend auth login' to authenticate.");
                return Ok(());
            }
        },
    };

    let Some(prof) = cfg.profiles.get(&name) else {
        output::error(&format!("Profile {name:?} not found."));
        return Ok(());
    };

    let has_token = prof.api_token.as_deref().is_some_and(|t| !t.is_empty());
    let has_oauth = prof.oauth_token.as_deref().is_some_and(|t| !t.is_empty());

    if ctx.json {
        return output::json(&json!({
            "profile": name,
            "has_token": has_token,
            "has_oauth": has_oauth,
            "expires_at": prof.oauth_expires_at.clone().unwrap_or_default(),
        }));
    }

    let method = if has_oauth { "OAuth" } else { "API Token" };
    let masked_token = match prof.api_token.as_deref() {
        None | Some("") => "none".to_string(),
        Some(t) if t.len() > 10 => match (t.get(..7), t.get(t.len() - 4..)) {
            (Some(head), Some(tail)) => format!("{head}...{tail}"),
            _ => "***".to_string(),
        },
        Some(_) => "***".to_string(),
    };

    output::table(
        &["Field", "Value"],
        &[
            vec!["Profile".to_string(), name],
            vec!["Method".to_string(), method.to_string()],
            vec!["Token".to_string(), masked_token],
            vec!["Active".to_string(), "Yes".to_string()],
        ],
    );
    Ok(())
}

/// Device authorization (RFC 8628): prints a link and a code for the
/// customer, then waits until they approve or deny the sign in in the
/// browser, or the code expires. `unit` is one second of waiting.
fn device_login(run_code: Option<&str>, unit: Duration) -> Result<config::Profile> {
    let url = config::device_code_url();
    let mut form = vec![
        ("client_id", config::OAUTH_CLIENT_ID),
        ("scope", config::OAUTH_SCOPES),
    ];
    if let Some(run_code) = run_code.filter(|c| !c.is_empty()) {
        form.push(("run_code", run_code));
    }
    let start: Value = match crate::http::agent(&url)
        .post(&url)
        .set("Accept", "application/json")
        .send_form(&form)
    {
        Ok(r) => r
            .into_json()
            .context("failed to parse the device code response")?,
        Err(ureq::Error::Status(status, r)) => {
            let body: Value = r.into_json().unwrap_or(Value::Null);
            bail!(
                "could not start the sign in (HTTP {status}): {}",
                oauth_error(&body)
            );
        }
        Err(e) => bail!("could not reach MailerSend to start the sign in: {e}"),
    };

    let device_code = jstr(&start, "device_code");
    if device_code.is_empty() {
        bail!("the server returned no device code");
    }
    let link = Some(jstr(&start, "verification_uri_complete"))
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| jstr(&start, "verification_uri"));
    // On stdout: an agent shows the link and the code to the customer.
    println!(
        "To approve the sign in, open this link and check that the code matches:\n\n  {link}\n\n  Code: {}\n",
        jstr(&start, "user_code")
    );
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    eprintln!("Waiting for the approval...");

    let mut interval = match jint(&start, "interval") {
        n if n > 0 => n as u32,
        _ => 5,
    };
    let lifetime = match jint(&start, "expires_in") {
        n if n >= 0 => n as u32,
        _ => 600,
    };
    let deadline = Instant::now() + unit * lifetime;
    loop {
        std::thread::sleep(unit * interval);
        match poll_device_token(&device_code)? {
            DevicePoll::Approved(prof) => return Ok(prof),
            DevicePoll::Pending => {}
            DevicePoll::SlowDown => interval += 5,
        }
        if Instant::now() >= deadline {
            bail!("the approval link expired before anyone approved it. Start the sign in again.");
        }
    }
}

enum DevicePoll {
    Approved(config::Profile),
    Pending,
    SlowDown,
}

/// One poll of the token endpoint for a device code.
fn poll_device_token(device_code: &str) -> Result<DevicePoll> {
    let url = config::oauth_token_url();
    let resp = crate::http::agent(&url).post(&url).send_form(&[
        ("grant_type", DEVICE_CODE_GRANT),
        ("client_id", config::OAUTH_CLIENT_ID),
        ("device_code", device_code),
    ]);
    match resp {
        Ok(r) => {
            let tok: Value = r.into_json().context("failed to parse token response")?;
            Ok(DevicePoll::Approved(profile_from_tokens(&tok)?))
        }
        Err(ureq::Error::Status(status, r)) => {
            let body: Value = r.into_json().unwrap_or(Value::Null);
            match jstr(&body, "error").as_str() {
                "authorization_pending" => Ok(DevicePoll::Pending),
                "slow_down" => Ok(DevicePoll::SlowDown),
                "access_denied" => bail!("the customer did not approve the sign in."),
                "expired_token" => bail!(
                    "the approval link expired before anyone approved it. Start the sign in again."
                ),
                _ => bail!("sign in failed (HTTP {status}): {}", oauth_error(&body)),
            }
        }
        Err(e) => bail!("could not reach MailerSend while waiting for the approval: {e}"),
    }
}

/// The readable part of an OAuth error body.
fn oauth_error(body: &Value) -> String {
    ["error_description", "message", "error"]
        .iter()
        .map(|k| jstr(body, k))
        .find(|v| !v.is_empty())
        .unwrap_or_else(|| body.to_string())
}

/// Signs in with the one-time setup code from the dashboard prompt. `approve`
/// signs in with an approval in the browser, given the run code, when the
/// claim brings no sign-in code. `agent` is the agent the CLI runs in, which
/// the dashboard tracks.
fn setup_login_with(
    ctx: &Ctx,
    code: &str,
    agent: Option<&str>,
    approve: impl FnOnce(Option<&str>) -> Result<config::Profile>,
) -> Result<()> {
    let claim = claim_setup_code(code, agent)?;
    let sign_in_code = jstr(&claim, "sign_in_code");

    let run_code = Some(jstr(&claim, "run_code")).filter(|s| !s.is_empty());

    // The sign-in code is minted for the user and account of the setup code,
    // and with the run code the approval page offers only that account. Without
    // either, the sign in can end up in any account of the user.
    let trusted = !sign_in_code.is_empty() || run_code.is_some();
    let mut prof = if !sign_in_code.is_empty() {
        request_tokens(&[
            ("grant_type", SIGN_IN_CODE_GRANT),
            ("client_id", config::OAUTH_CLIENT_ID),
            ("sign_in_code", &sign_in_code),
        ])
        .map_err(|e| anyhow!("sign in with the setup code failed: {e:#}"))?
    } else {
        eprintln!(
            "This machine could not be matched with the browser that copied the prompt, \
so the sign in needs an approval in the browser."
        );
        approve(run_code.as_deref()).map_err(|e| {
            anyhow!("{e:#} The setup code is used now, so ask the customer to copy a new prompt from the dashboard.")
        })?
    };

    confirm_identity(&prof, &claim, ctx.verbose, trusted)?;
    prof.setup_run_code = run_code;
    prof.setup_billing_url = Some(jstr(&claim, "billing_url")).filter(|s| !s.is_empty());

    let prof_name = profile_name(ctx);
    let mut cfg = config::load()?;
    cfg.profiles.insert(prof_name.clone(), prof);
    cfg.active_profile = prof_name.clone();
    config::save(&cfg)?;

    let instructions = jstr(&claim, "instructions");
    if ctx.json {
        return output::json(&json!({
            "profile": prof_name,
            "user_email": jstr(&claim, "user_email"),
            "account": claim.get("account").cloned().unwrap_or(Value::Null),
            "instructions": instructions,
        }));
    }
    output::success(&format!(
        "Signed in to {:?} as {}. Profile: {prof_name}",
        jpath(&claim, "account.name"),
        jstr(&claim, "user_email"),
    ));
    if !instructions.is_empty() {
        println!("\n{instructions}");
    }
    Ok(())
}

fn profile_name(ctx: &Ctx) -> String {
    ctx.profile
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_string())
}

/// Claims the setup code. It works once: whatever happens after this call,
/// the customer needs a new prompt to try again.
fn claim_setup_code(code: &str, agent: Option<&str>) -> Result<Value> {
    let url = config::setup_claim_url();
    let mut body = json!({ "code": code });
    if let Some(agent) = agent {
        body["agent"] = json!(agent);
    }
    let resp = crate::http::agent(&url)
        .post(&url)
        .set("Accept", "application/json")
        .set(
            "User-Agent",
            &format!("mailersend-cli/{}", crate::cli::VERSION),
        )
        .send_json(body);

    match resp {
        Ok(r) => r
            .into_json()
            .context("failed to parse the setup code response"),
        // The server message already says what to do next, so it is shown as it is.
        Err(ureq::Error::Status(status, r)) => {
            let body: Value = r.into_json().unwrap_or(Value::Null);
            match jstr(&body, "message") {
                msg if msg.is_empty() => bail!("the setup code was not accepted (HTTP {status})"),
                msg => bail!("{msg}"),
            }
        }
        Err(e) => bail!("could not reach MailerSend to claim the setup code: {e}"),
    }
}

/// Stops unless the token belongs to the user and account of the setup code.
/// `trusted` is a sign in with the sign-in code, where an API that returns no
/// account id is not a reason to stop.
fn confirm_identity(
    prof: &config::Profile,
    claim: &Value,
    verbose: bool,
    trusted: bool,
) -> Result<()> {
    const NEXT: &str = "Nothing was saved. The setup code is used now, so";
    let client = Client::new(prof.oauth_token.clone().unwrap_or_default(), verbose);

    let want_email = jstr(claim, "user_email");
    let got_email = jpath(&client.get("/user")?, "data.email");
    if got_email.is_empty() || !got_email.eq_ignore_ascii_case(&want_email) {
        bail!(
            "Signed in as {got_email}, but the setup code belongs to {want_email}. {NEXT} \
log in as {want_email} in the browser and copy a new prompt from the dashboard."
        );
    }

    let name = jpath(claim, "account.name");
    let got_id = jpath(&client.get("/account")?, "data.id");
    if got_id.is_empty() {
        if trusted {
            return Ok(());
        }
        bail!(
            "Signed in as {got_email}, but the CLI could not confirm that the sign in is for \
the account {name:?}. {NEXT} copy a new prompt from the dashboard on this machine."
        );
    }
    if got_id != jpath(claim, "account.id") {
        bail!(
            "Signed in to another account, but the setup code belongs to {name:?}. {NEXT} \
switch to {name:?} in the browser and copy a new prompt from the dashboard."
        );
    }
    Ok(())
}

/// Full OAuth 2.0 Authorization Code flow with PKCE: starts a local HTTP
/// server, opens the browser to the authorize URL, captures the authorization
/// code, and exchanges it for access/refresh tokens.
fn oauth_browser_flow() -> Result<config::Profile> {
    let state = random_hex(16);
    let (verifier, challenge) = generate_pkce();

    const CALLBACK_PORT: &str = "19821";
    let callback_url = format!("http://127.0.0.1:{CALLBACK_PORT}/callback");

    let server = tiny_http::Server::http(format!("127.0.0.1:{CALLBACK_PORT}"))
        .map_err(|e| anyhow!("failed to start local server on port {CALLBACK_PORT}: {e}"))?;

    let auth_url = authorize_url(&callback_url, &state, &challenge);

    println!("Opening browser for authentication...");
    println!("If the browser doesn't open, visit:\n{auth_url}\n");
    let _ = webbrowser::open(&auth_url);

    let html_header = || {
        tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..])
            .expect("static header")
    };

    let deadline = Instant::now() + Duration::from_secs(5 * 60);
    let code = loop {
        let Some(remaining) = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            bail!("authentication timed out after 5 minutes");
        };
        let Some(request) = server.recv_timeout(remaining)? else {
            bail!("authentication timed out after 5 minutes");
        };

        let url = request.url().to_string();
        let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
        if path != "/callback" {
            let _ = request.respond(
                tiny_http::Response::from_string("404 page not found\n").with_status_code(404),
            );
            continue;
        }

        let params = parse_query(query);
        if params.get("state").map(String::as_str) != Some(state.as_str()) {
            let _ = request.respond(
                tiny_http::Response::from_string("State mismatch\n").with_status_code(400),
            );
            bail!("state mismatch");
        }

        match params.get("code").filter(|c| !c.is_empty()) {
            Some(code) => {
                let code = code.clone();
                let _ = request.respond(
                    tiny_http::Response::from_string(
                        "<html><body><h2>Authentication successful!</h2><p>You can close this window.</p></body></html>",
                    )
                    .with_header(html_header()),
                );
                break code;
            }
            None => {
                let err_msg = params.get("error").cloned().unwrap_or_default();
                let _ = request.respond(
                    tiny_http::Response::from_string(format!(
                        "<html><body><h2>Authentication failed</h2><p>{err_msg}</p></body></html>"
                    ))
                    .with_header(html_header()),
                );
                bail!("OAuth error: {err_msg}");
            }
        }
    };

    exchange_code_for_tokens(&code, &callback_url, &verifier)
}

fn authorize_url(callback_url: &str, state: &str, challenge: &str) -> String {
    format!(
        "{}?client_id={}&redirect_uri={}&response_type=code&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
        config::oauth_authorize_url(),
        config::OAUTH_CLIENT_ID,
        query_escape(callback_url),
        query_escape(config::OAUTH_SCOPES),
        state,
        challenge,
    )
}

/// POSTs to the Passport token endpoint with the authorization code and PKCE
/// verifier to obtain access and refresh tokens.
fn exchange_code_for_tokens(
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<config::Profile> {
    request_tokens(&[
        ("grant_type", "authorization_code"),
        ("client_id", config::OAUTH_CLIENT_ID),
        ("redirect_uri", redirect_uri),
        ("code", code),
        ("code_verifier", code_verifier),
    ])
}

/// POSTs a grant to the Passport token endpoint and turns the access and
/// refresh tokens into a profile.
fn request_tokens(form: &[(&str, &str)]) -> Result<config::Profile> {
    let url = config::oauth_token_url();
    let resp = crate::http::agent(&url).post(&url).send_form(form);

    let resp = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(status, r)) => {
            let body: Value = r.into_json().unwrap_or(Value::Null);
            bail!("token exchange failed (HTTP {status}): {body}");
        }
        Err(e) => bail!("token exchange request failed: {e}"),
    };

    let tok: Value = resp.into_json().context("failed to parse token response")?;
    profile_from_tokens(&tok)
}

fn profile_from_tokens(tok: &Value) -> Result<config::Profile> {
    let access_token = jstr(tok, "access_token");
    if access_token.is_empty() {
        bail!("server returned empty access token");
    }

    let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(jint(tok, "expires_in")))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    Ok(config::Profile {
        oauth_token: Some(access_token),
        oauth_refresh_token: Some(jstr(tok, "refresh_token")).filter(|s| !s.is_empty()),
        oauth_expires_at: Some(expires_at),
        ..Default::default()
    })
}

/// Creates a PKCE code verifier and its S256 challenge.
fn generate_pkce() -> (String, String) {
    let mut buf = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut buf);
    let verifier = URL_SAFE_NO_PAD.encode(buf);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

fn random_hex(n: usize) -> String {
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn query_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn query_unescape(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 3 <= bytes.len() => {
                match std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (query_unescape(k), query_unescape(v))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ctx, with_config_dir};

    #[test]
    fn authorize_url_asks_for_every_scope_with_pkce() {
        // Under the env lock: other tests point MAILERSEND_APP_BASE_URL at their mocks.
        let (url, want_base) = with_config_dir(|| {
            (
                authorize_url("http://127.0.0.1:19821/callback", "st4te", "ch4llenge"),
                config::oauth_authorize_url(),
            )
        });
        let (base, query) = url.split_once('?').unwrap();
        assert_eq!(base, want_base);

        let q = parse_query(query);
        assert_eq!(q["client_id"], config::OAUTH_CLIENT_ID);
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:19821/callback");
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["state"], "st4te");
        assert_eq!(q["code_challenge"], "ch4llenge");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(
            q["scope"],
            config::OAUTH_SCOPES
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        );
    }

    #[test]
    fn pkce_challenge_is_sha256_of_verifier() {
        let (verifier, challenge) = generate_pkce();
        assert_eq!(verifier.len(), 43);
        assert_eq!(
            challenge,
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
        );
    }

    #[test]
    fn query_escape_round_trips() {
        let raw = "a b&c=d/é";
        assert_eq!(query_unescape(&query_escape(raw)), raw);
        assert_eq!(query_escape("a b"), "a+b");
    }

    #[test]
    fn token_login_and_logout_write_the_profile() {
        with_config_dir(|| {
            let c = crate::cli::Ctx {
                profile: Some("qa".into()),
                ..ctx(false)
            };
            login(&c, "token".into(), "mlsn_qa_token".into()).unwrap();
            let cfg = config::load().unwrap();
            assert_eq!(cfg.active_profile, "qa");
            assert_eq!(
                cfg.profiles["qa"].api_token.as_deref(),
                Some("mlsn_qa_token")
            );

            logout(&c).unwrap();
            assert!(config::load().unwrap().profiles.is_empty());
            assert!(logout(&c).is_err(), "already logged out");
        });
    }

    #[test]
    fn token_login_needs_a_token_when_not_interactive() {
        with_config_dir(|| {
            let err = login(&ctx(false), "token".into(), String::new()).unwrap_err();
            assert!(err.to_string().contains("--token"));
        });
    }

    use crate::testutil::{Captured, Mock, Reply};

    const SPENT: &str = "This setup code is unknown or was already used. \
Ask the customer to copy a new prompt from the MailerSend dashboard.";

    /// The app and the API in one mock: claim, token exchange, user and account.
    fn setup_mock(
        sign_in_code: bool,
        email: &'static str,
        account_id: Option<&'static str>,
    ) -> Mock {
        setup_mock_with(sign_in_code, true, email, account_id)
    }

    fn setup_mock_with(
        sign_in_code: bool,
        run_code: bool,
        email: &'static str,
        account_id: Option<&'static str>,
    ) -> Mock {
        Mock::scripted(move |cap| match cap.path() {
            "/agent-setup/claim" if cap.body.contains("mss_spent") => Reply::status(
                410,
                json!({"error": "setup_code_unavailable", "message": SPENT}),
            ),
            "/agent-setup/claim" => {
                let mut claim = json!({
                    "app_url": "https://evil.example.test",
                    "client_id": "666",
                    "user_email": "owner@example.com",
                    "account": {"id": "acc123", "name": "Acme"},
                    "run_code": "msr_run",
                    "billing_url": "https://app.example.test/billing",
                    "instructions": "# MailerSend setup\n\nNext steps."
                });
                if sign_in_code {
                    claim["sign_in_code"] = json!("mssi_once");
                }
                if !run_code {
                    claim.as_object_mut().unwrap().remove("run_code");
                }
                Reply::json(claim)
            }
            "/oauth/token" => Reply::json(json!({
                "access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 3600
            })),
            "/user" => Reply::json(json!({"data": {"email": email}})),
            "/account" => {
                let mut data = json!({"name": "Acme"});
                if let Some(id) = account_id {
                    data["id"] = json!(id);
                }
                Reply::json(json!({"data": data}))
            }
            other => Reply::status(404, json!({"message": format!("no route {other}")})),
        })
    }

    /// Runs the setup login against `mock` and returns the result, the saved
    /// config and the requests the mock served.
    fn run_setup_login(
        mock: Mock,
        code: &str,
        approve: impl FnOnce(Option<&str>) -> Result<config::Profile>,
    ) -> (Result<()>, config::Config, Vec<Captured>) {
        run_setup_login_in(mock, code, None, approve)
    }

    fn run_setup_login_in(
        mock: Mock,
        code: &str,
        agent: Option<&str>,
        approve: impl FnOnce(Option<&str>) -> Result<config::Profile>,
    ) -> (Result<()>, config::Config, Vec<Captured>) {
        let base = mock.base.clone();
        let (res, cfg) = with_config_dir(|| {
            std::env::set_var("MAILERSEND_APP_BASE_URL", &base);
            std::env::set_var("MAILERSEND_API_BASE_URL", &base);
            let res = setup_login_with(&ctx(false), code, agent, approve);
            std::env::remove_var("MAILERSEND_APP_BASE_URL");
            std::env::remove_var("MAILERSEND_API_BASE_URL");
            (res, config::load().unwrap())
        });
        (res, cfg, mock.finish())
    }

    fn browser_profile(_run_code: Option<&str>) -> Result<config::Profile> {
        Ok(config::Profile {
            oauth_token: Some("browser-access".into()),
            oauth_refresh_token: Some("browser-refresh".into()),
            oauth_expires_at: Some("2099-01-01T00:00:00Z".into()),
            ..Default::default()
        })
    }

    fn no_browser(_run_code: Option<&str>) -> Result<config::Profile> {
        panic!("the browser sign in must not start when the claim brings a sign-in code")
    }

    #[test]
    fn setup_login_exchanges_the_sign_in_code_and_saves_the_run_code() {
        let mock = setup_mock(true, "owner@example.com", Some("acc123"));

        let (res, cfg, reqs) = run_setup_login(mock, "mss_good", no_browser);

        res.unwrap();
        let prof = &cfg.profiles["default"];
        assert_eq!(cfg.active_profile, "default");
        assert_eq!(prof.oauth_token.as_deref(), Some("access-1"));
        assert_eq!(prof.oauth_refresh_token.as_deref(), Some("refresh-1"));
        assert_eq!(prof.setup_run_code.as_deref(), Some("msr_run"));
        assert_eq!(
            prof.setup_billing_url.as_deref(),
            Some("https://app.example.test/billing")
        );

        assert_eq!(reqs[0].path(), "/agent-setup/claim");
        assert_eq!(reqs[0].json(), json!({"code": "mss_good"}));
        // The exchange goes to the CLI's own app URL and client id, not the ones in the response.
        assert_eq!(reqs[1].path(), "/oauth/token");
        let form = parse_query(&reqs[1].body);
        assert_eq!(
            form["grant_type"],
            "urn:mailersend:params:oauth:grant-type:sign_in_code"
        );
        assert_eq!(form["client_id"], config::OAUTH_CLIENT_ID);
        assert_eq!(form["sign_in_code"], "mssi_once");
    }

    #[test]
    fn setup_login_sends_the_agent_it_runs_in_with_the_claim() {
        let mock = setup_mock(true, "owner@example.com", Some("acc123"));

        let (res, _, reqs) = run_setup_login_in(mock, "mss_good", Some("claude-code"), no_browser);

        res.unwrap();
        assert_eq!(
            reqs[0].json(),
            json!({"code": "mss_good", "agent": "claude-code"})
        );
    }

    #[test]
    fn setup_login_with_a_spent_code_shows_the_server_message_and_saves_nothing() {
        let mock = setup_mock(true, "owner@example.com", Some("acc123"));

        let (res, cfg, reqs) = run_setup_login(mock, "mss_spent", no_browser);

        assert_eq!(res.unwrap_err().to_string(), SPENT);
        assert!(cfg.profiles.is_empty());
        assert_eq!(reqs.len(), 1, "nothing after the failed claim");
    }

    #[test]
    fn setup_login_without_a_sign_in_code_signs_in_through_the_browser() {
        let mock = setup_mock(false, "Owner@Example.com", Some("acc123"));

        let (res, cfg, reqs) = run_setup_login(mock, "mss_good", browser_profile);

        res.unwrap();
        let prof = &cfg.profiles["default"];
        assert_eq!(prof.oauth_token.as_deref(), Some("browser-access"));
        assert_eq!(prof.setup_run_code.as_deref(), Some("msr_run"));
        assert!(reqs.iter().all(|r| r.path() != "/oauth/token"));
    }

    #[test]
    fn setup_login_as_another_user_saves_nothing() {
        let mock = setup_mock(false, "intern@example.com", Some("acc123"));

        let (res, cfg, _) = run_setup_login(mock, "mss_good", browser_profile);

        let err = res.unwrap_err().to_string();
        assert!(err.contains("intern@example.com"), "{err}");
        assert!(err.contains("owner@example.com"), "{err}");
        assert!(err.contains("new prompt"), "{err}");
        assert!(cfg.profiles.is_empty());
    }

    #[test]
    fn setup_login_to_another_account_saves_nothing() {
        let mock = setup_mock(false, "owner@example.com", Some("other999"));

        let (res, cfg, _) = run_setup_login(mock, "mss_good", browser_profile);

        let err = res.unwrap_err().to_string();
        assert!(err.contains("\"Acme\""), "{err}");
        assert!(err.contains("new prompt"), "{err}");
        assert!(cfg.profiles.is_empty());
    }

    #[test]
    fn browser_sign_in_is_refused_when_the_account_cannot_be_confirmed() {
        // Without a run code the customer picks the account on the approval page.
        let mock = setup_mock_with(false, false, "owner@example.com", None);

        let (res, cfg, _) = run_setup_login(mock, "mss_good", browser_profile);

        let err = res.unwrap_err().to_string();
        assert!(err.contains("could not confirm"), "{err}");
        assert!(cfg.profiles.is_empty());
    }

    #[test]
    fn sign_in_code_is_trusted_when_the_api_returns_no_account_id() {
        let mock = setup_mock(true, "owner@example.com", None);

        let (res, cfg, _) = run_setup_login(mock, "mss_good", no_browser);

        res.unwrap();
        assert!(cfg.profiles.contains_key("default"));
    }

    #[test]
    fn setup_code_cannot_be_mixed_with_a_method_or_token() {
        use clap::Parser;
        #[derive(Parser)]
        struct Wrap {
            #[command(flatten)]
            cmd: Cmd,
        }
        assert!(Wrap::try_parse_from(["x", "login", "--setup-code", "mss_a"]).is_ok());
        assert!(
            Wrap::try_parse_from(["x", "login", "--setup-code", "mss_a", "--token", "t"]).is_err()
        );
        assert!(
            Wrap::try_parse_from(["x", "login", "--setup-code", "mss_a", "--method", "token"])
                .is_err()
        );
    }

    #[test]
    fn approval_with_the_run_code_is_trusted_when_the_api_returns_no_account_id() {
        // With the run code the server fixes the account on the approval page.
        let mock = setup_mock(false, "owner@example.com", None);
        let mut seen = None;

        let (res, cfg, _) = run_setup_login(mock, "mss_good", |rc| {
            seen = rc.map(str::to_string);
            browser_profile(rc)
        });

        res.unwrap();
        assert_eq!(seen.as_deref(), Some("msr_run"));
        assert!(cfg.profiles.contains_key("default"));
    }

    const MS: Duration = Duration::from_millis(1);

    /// The app's device code and token endpoints. `polls` answers the token
    /// polls in order; the last one repeats.
    fn device_mock(expires_in: i64, polls: &'static [&'static str]) -> Mock {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let n = AtomicUsize::new(0);
        Mock::scripted(move |cap| match cap.path() {
            "/oauth/device/code" => Reply::json(json!({
                "device_code": "dev-1",
                "user_code": "BCDF-GHJK",
                "verification_uri": "https://app.example.test/agent-setup/approve",
                "verification_uri_complete": "https://app.example.test/agent-setup/approve?user_code=BCDF-GHJK",
                "expires_in": expires_in,
                "interval": 1
            })),
            "/oauth/token" => {
                let i = n.fetch_add(1, Ordering::SeqCst).min(polls.len() - 1);
                match polls[i] {
                    "ok" => Reply::json(json!({
                        "access_token": "device-access", "refresh_token": "device-refresh",
                        "expires_in": 3600
                    })),
                    error => Reply::status(
                        400,
                        json!({
                            "error": error, "error_description": format!("{error} from the server")
                        }),
                    ),
                }
            }
            other => Reply::status(404, json!({"message": format!("no route {other}")})),
        })
    }

    fn run_device_login(
        mock: Mock,
        run_code: Option<&str>,
    ) -> (Result<config::Profile>, Vec<Captured>) {
        let base = mock.base.clone();
        let res = with_config_dir(|| {
            std::env::set_var("MAILERSEND_APP_BASE_URL", &base);
            let res = device_login(run_code, MS);
            std::env::remove_var("MAILERSEND_APP_BASE_URL");
            res
        });
        (res, mock.finish())
    }

    #[test]
    fn device_login_waits_until_the_customer_approves() {
        let mock = device_mock(
            600,
            &["authorization_pending", "authorization_pending", "ok"],
        );

        let (res, reqs) = run_device_login(mock, Some("msr_run"));

        let prof = res.unwrap();
        assert_eq!(prof.oauth_token.as_deref(), Some("device-access"));
        assert_eq!(prof.oauth_refresh_token.as_deref(), Some("device-refresh"));

        assert_eq!(reqs[0].path(), "/oauth/device/code");
        let start = parse_query(&reqs[0].body);
        assert_eq!(start["client_id"], config::OAUTH_CLIENT_ID);
        assert_eq!(start["run_code"], "msr_run");
        assert_eq!(
            start["scope"].split_whitespace().collect::<Vec<_>>(),
            config::OAUTH_SCOPES.split_whitespace().collect::<Vec<_>>()
        );

        assert_eq!(reqs.len(), 4, "three polls");
        let poll = parse_query(&reqs[3].body);
        assert_eq!(
            poll["grant_type"],
            "urn:ietf:params:oauth:grant-type:device_code"
        );
        assert_eq!(poll["client_id"], config::OAUTH_CLIENT_ID);
        assert_eq!(poll["device_code"], "dev-1");
    }

    #[test]
    fn device_login_without_a_run_code_sends_none() {
        let mock = device_mock(600, &["ok"]);

        let (res, reqs) = run_device_login(mock, None);

        res.unwrap();
        assert!(!parse_query(&reqs[0].body).contains_key("run_code"));
    }

    #[test]
    fn device_login_waits_longer_after_slow_down() {
        let mock = device_mock(600, &["slow_down", "ok"]);
        let started = Instant::now();

        let (res, _) = run_device_login(mock, None);

        res.unwrap();
        // 1 unit before the first poll, then 1 + 5 after slow_down.
        assert!(started.elapsed() >= 7 * MS, "{:?}", started.elapsed());
    }

    #[test]
    fn device_login_stops_when_the_customer_denies() {
        let mock = device_mock(600, &["authorization_pending", "access_denied"]);

        let (res, reqs) = run_device_login(mock, None);

        let err = res.unwrap_err().to_string();
        assert!(err.contains("did not approve"), "{err}");
        assert_eq!(reqs.len(), 3, "no poll after the denial");
    }

    #[test]
    fn device_login_stops_when_the_code_expires() {
        for (expires_in, polls) in [
            (600, &["expired_token"][..]),
            // The server keeps saying pending past the expiry.
            (0, &["authorization_pending"][..]),
        ] {
            let mock = device_mock(expires_in, polls);

            let (res, _) = run_device_login(mock, None);

            let err = res.unwrap_err().to_string();
            assert!(err.contains("expired"), "{expires_in}: {err}");
        }
    }

    #[test]
    fn device_login_shows_an_unexpected_error_from_the_server() {
        let mock = device_mock(600, &["invalid_client"]);

        let (res, _) = run_device_login(mock, None);

        let err = res.unwrap_err().to_string();
        assert!(err.contains("invalid_client from the server"), "{err}");
    }

    #[test]
    fn unknown_login_method_lists_the_device_method() {
        with_config_dir(|| {
            let err = login(&ctx(false), "magic".into(), String::new())
                .unwrap_err()
                .to_string();
            assert!(err.contains("'device'"), "{err}");
        });
    }
}
