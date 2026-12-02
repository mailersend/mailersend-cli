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

#[derive(Args)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Log in to MailerSend
    #[command(long_about = "Authenticate via API token or OAuth browser flow.\n\n\
With --setup-code, sign in with the one-time code from the \"Copy prompt\" card in the \
dashboard and print the next setup steps. The code works once and expires in 10 minutes.")]
    Login {
        /// auth method: token or oauth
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
                setup_login_with(ctx, &setup_code, oauth_browser_flow)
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
                "API Token (less secure)".to_string(),
            ],
            vec!["oauth".to_string(), "token".to_string()],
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
        other => bail!("unknown auth method: {other} (use 'token' or 'oauth')"),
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

/// Signs in with the one-time setup code from the dashboard prompt. `approve`
/// signs in through the browser when the claim brings no sign-in code.
fn setup_login_with(
    ctx: &Ctx,
    code: &str,
    approve: impl FnOnce() -> Result<config::Profile>,
) -> Result<()> {
    let claim = claim_setup_code(code)?;
    let sign_in_code = jstr(&claim, "sign_in_code");

    // The sign-in code is minted for the user and account of the setup code. A
    // browser sign in can end up as anyone, in any of their accounts.
    let trusted = !sign_in_code.is_empty();
    let mut prof = if trusted {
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
        approve().map_err(|e| anyhow!("browser sign in failed: {e:#}"))?
    };

    confirm_identity(&prof, &claim, ctx.verbose, trusted)?;
    prof.setup_run_code = Some(jstr(&claim, "run_code")).filter(|s| !s.is_empty());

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
fn claim_setup_code(code: &str) -> Result<Value> {
    let resp = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .build()
        .post(&config::setup_claim_url())
        .set("Accept", "application/json")
        .set(
            "User-Agent",
            &format!("mailersend-cli/{}", crate::cli::VERSION),
        )
        .send_json(json!({ "code": code }));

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
    let resp = ureq::post(&config::oauth_token_url()).send_form(form);

    let resp = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(status, r)) => {
            let body: Value = r.into_json().unwrap_or(Value::Null);
            bail!("token exchange failed (HTTP {status}): {body}");
        }
        Err(e) => bail!("token exchange request failed: {e}"),
    };

    let tok: Value = resp.into_json().context("failed to parse token response")?;

    let access_token = jstr(&tok, "access_token");
    if access_token.is_empty() {
        bail!("server returned empty access token");
    }

    let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(jint(&tok, "expires_in")))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    Ok(config::Profile {
        oauth_token: Some(access_token),
        oauth_refresh_token: Some(jstr(&tok, "refresh_token")).filter(|s| !s.is_empty()),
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
        let url = authorize_url("http://127.0.0.1:19821/callback", "st4te", "ch4llenge");
        let (base, query) = url.split_once('?').unwrap();
        assert_eq!(base, config::oauth_authorize_url());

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
                    "instructions": "# MailerSend setup\n\nNext steps."
                });
                if sign_in_code {
                    claim["sign_in_code"] = json!("mssi_once");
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
        approve: impl FnOnce() -> Result<config::Profile>,
    ) -> (Result<()>, config::Config, Vec<Captured>) {
        let base = mock.base.clone();
        let (res, cfg) = with_config_dir(|| {
            std::env::set_var("MAILERSEND_APP_BASE_URL", &base);
            std::env::set_var("MAILERSEND_API_BASE_URL", &base);
            let res = setup_login_with(&ctx(false), code, approve);
            std::env::remove_var("MAILERSEND_APP_BASE_URL");
            std::env::remove_var("MAILERSEND_API_BASE_URL");
            (res, config::load().unwrap())
        });
        (res, cfg, mock.finish())
    }

    fn browser_profile() -> Result<config::Profile> {
        Ok(config::Profile {
            oauth_token: Some("browser-access".into()),
            oauth_refresh_token: Some("browser-refresh".into()),
            oauth_expires_at: Some("2099-01-01T00:00:00Z".into()),
            ..Default::default()
        })
    }

    fn no_browser() -> Result<config::Profile> {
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
        let mock = setup_mock(false, "owner@example.com", None);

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
}
