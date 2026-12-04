use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

pub const OAUTH_CLIENT_ID: &str = "1007";
pub const DEFAULT_APP_BASE_URL: &str = "https://app.mailersend.com";
// Every "full" scope from the API token docs, so OAuth logins can use every command.
pub const OAUTH_SCOPES: &str = "email_full tokens_full webhooks_full templates_full inbounds_full \
     domains_full activity_full analytics_full suppressions_full sms_full \
     email_verification_full recipients_full sender_identity_full \
     smtp_users_full users_full dmarc_monitoring_full blocklist_monitoring_full \
     whatsapp_full";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Profile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_expires_at: Option<String>,
    /// Identifies the agent setup run when reporting checklist steps. Useless
    /// without the OAuth token it was issued with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_run_code: Option<String>,
    /// The app's billing page from the setup claim, for `setup plan`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_billing_url: Option<String>,
}

/// The app host, for OAuth and the setup code claim. `MAILERSEND_APP_BASE_URL`
/// points it at another environment, like `MAILERSEND_API_BASE_URL` does for the API.
pub fn app_base_url() -> String {
    std::env::var("MAILERSEND_APP_BASE_URL")
        .ok()
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_APP_BASE_URL.to_string())
}

pub fn oauth_authorize_url() -> String {
    format!("{}/oauth/authorize", app_base_url())
}

pub fn oauth_token_url() -> String {
    format!("{}/oauth/token", app_base_url())
}

pub fn setup_claim_url() -> String {
    format!("{}/agent-setup/claim", app_base_url())
}

pub fn setup_test_email_url() -> String {
    format!("{}/agent-setup/test-email", app_base_url())
}

pub fn device_code_url() -> String {
    format!("{}/oauth/device/code", app_base_url())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub active_profile: String,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

pub fn dir() -> Result<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Ok(PathBuf::from(xdg).join("mailersend"));
        }
    }
    // PowerShell and cmd on Windows set no HOME. The home folder is the same
    // one Git Bash uses as HOME, so every shell reads the same config.
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .ok_or_else(|| {
            anyhow!("could not determine the home folder: set HOME or XDG_CONFIG_HOME")
        })?;
    Ok(home.join(".config").join("mailersend"))
}

pub fn path() -> Result<PathBuf> {
    Ok(dir()?.join("config.yaml"))
}

pub fn load() -> Result<Config> {
    let p = path()?;
    let data = match std::fs::read_to_string(&p) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(e) => return Err(e).context("failed to read config"),
    };
    let cfg: Config = serde_yaml::from_str(&data).context("failed to parse config")?;
    Ok(cfg)
}

pub fn save(cfg: &Config) -> Result<()> {
    let p = path()?;
    let parent = p.parent().expect("config path has parent");
    std::fs::create_dir_all(parent).context("failed to create config directory")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let data = serde_yaml::to_string(cfg).context("failed to marshal config")?;
    std::fs::write(&p, data).context("failed to write config")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Returns the active (or first) profile name and profile.
pub fn active_profile(cfg: &Config) -> Result<(String, Profile)> {
    let name = if cfg.active_profile.is_empty() {
        cfg.profiles
            .keys()
            .next()
            .cloned()
            .ok_or_else(|| anyhow!("no profiles configured — run 'mailersend auth login' or 'mailersend profile add <name>'"))?
    } else {
        cfg.active_profile.clone()
    };
    let prof = cfg
        .profiles
        .get(&name)
        .cloned()
        .ok_or_else(|| anyhow!("profile {name:?} not found"))?;
    Ok((name, prof))
}

fn resolve_profile(cfg: &Config, profile_override: Option<&str>) -> Result<(String, Profile)> {
    match profile_override {
        Some(name) if !name.is_empty() => {
            let prof = cfg
                .profiles
                .get(name)
                .cloned()
                .ok_or_else(|| anyhow!("profile {name:?} not found"))?;
            Ok((name.to_string(), prof))
        }
        _ => active_profile(cfg),
    }
}

/// The setup run code saved at sign in, for the selected or active profile.
pub fn setup_run_code(profile_override: Option<&str>) -> Option<String> {
    let cfg = load().ok()?;
    let (_, prof) = resolve_profile(&cfg, profile_override).ok()?;
    prof.setup_run_code.filter(|c| !c.is_empty())
}

/// The billing page saved at sign in, or the app's billing page.
pub fn setup_billing_url(profile_override: Option<&str>) -> String {
    load()
        .ok()
        .and_then(|cfg| resolve_profile(&cfg, profile_override).ok())
        .and_then(|(_, prof)| prof.setup_billing_url)
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| format!("{}/billing", app_base_url()))
}

/// Token resolution: env var MAILERSEND_API_TOKEN > profile override > active
/// profile. OAuth tokens close to expiry are refreshed and persisted.
pub fn get_token(profile_override: Option<&str>) -> Result<String> {
    if let Ok(token) = std::env::var("MAILERSEND_API_TOKEN") {
        if !token.is_empty() {
            return Ok(token);
        }
    }

    let mut cfg = load()?;
    let (name, prof) = resolve_profile(&cfg, profile_override)?;

    if let Some(token) = prof.api_token.as_deref() {
        if !token.is_empty() {
            return Ok(token.to_string());
        }
    }
    if let Some(oauth_token) = prof.oauth_token.clone() {
        if let (Some(expires_at), Some(refresh_token)) = (
            prof.oauth_expires_at.as_deref(),
            prof.oauth_refresh_token.clone(),
        ) {
            if let Ok(expires_at) = chrono::DateTime::parse_from_rfc3339(expires_at) {
                let now = chrono::Utc::now();
                if now > expires_at.with_timezone(&chrono::Utc) - chrono::Duration::minutes(5) {
                    match refresh_oauth_token(&refresh_token) {
                        Ok(mut refreshed) => {
                            // The refresh response knows nothing about the setup run.
                            refreshed.setup_run_code = prof.setup_run_code.clone();
                            refreshed.setup_billing_url = prof.setup_billing_url.clone();
                            let token = refreshed.oauth_token.clone().unwrap_or_default();
                            cfg.profiles.insert(name, refreshed);
                            let _ = save(&cfg);
                            return Ok(token);
                        }
                        Err(refresh_err) => {
                            // If refresh fails but token isn't actually expired yet, use it anyway.
                            if now < expires_at.with_timezone(&chrono::Utc) {
                                return Ok(oauth_token);
                            }
                            bail!("OAuth token expired and refresh failed: {refresh_err}");
                        }
                    }
                }
            }
        }
        return Ok(oauth_token);
    }
    bail!("no token found — run 'mailersend auth login' or set MAILERSEND_API_TOKEN")
}

/// Exchanges a refresh token for a new access token.
pub fn refresh_oauth_token(refresh_token: &str) -> Result<Profile> {
    let url = oauth_token_url();
    let resp = crate::http::agent(&url)
        .post(&url)
        .send_form(&[
            ("grant_type", "refresh_token"),
            ("client_id", OAUTH_CLIENT_ID),
            ("refresh_token", refresh_token),
        ])
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => anyhow!("refresh failed (HTTP {code})"),
            other => anyhow!("refresh request failed: {other}"),
        })?;

    #[derive(Deserialize)]
    struct TokenResponse {
        access_token: String,
        #[serde(default)]
        refresh_token: String,
        #[serde(default)]
        expires_in: i64,
    }
    let tok: TokenResponse = resp
        .into_json()
        .context("failed to parse refresh response")?;
    if tok.access_token.is_empty() {
        bail!("server returned empty access token on refresh");
    }

    let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(tok.expires_in))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    Ok(Profile {
        oauth_token: Some(tok.access_token),
        oauth_refresh_token: Some(tok.refresh_token).filter(|s| !s.is_empty()),
        oauth_expires_at: Some(expires_at),
        ..Profile::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{with_config_dir, Mock};
    use serde_json::json;

    /// Runs `f` with the env variables set (`None` = unset) and puts the old
    /// values back.
    fn with_env<T>(vars: &[(&str, Option<&str>)], f: impl FnOnce() -> T) -> T {
        let _guard = crate::api::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let old: Vec<_> = vars
            .iter()
            .map(|(k, _)| (*k, std::env::var_os(k)))
            .collect();
        for (k, v) in vars {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let out = f();
        for (k, v) in old {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        out
    }

    #[test]
    fn config_dir_prefers_xdg_config_home() {
        let got = with_env(
            &[
                ("XDG_CONFIG_HOME", Some("/xdg")),
                ("HOME", Some("/home/ann")),
            ],
            dir,
        );

        assert_eq!(got.unwrap(), PathBuf::from("/xdg").join("mailersend"));
    }

    #[test]
    fn config_dir_uses_home_without_xdg_config_home() {
        let got = with_env(
            &[("XDG_CONFIG_HOME", None), ("HOME", Some("/home/ann"))],
            dir,
        );

        assert_eq!(
            got.unwrap(),
            PathBuf::from("/home/ann")
                .join(".config")
                .join("mailersend")
        );
    }

    // PowerShell and cmd on Windows set neither variable.
    #[test]
    fn config_dir_falls_back_to_the_home_folder_without_home() {
        for home in [None, Some("")] {
            let (got, folder) = with_env(&[("XDG_CONFIG_HOME", None), ("HOME", home)], || {
                (dir(), std::env::home_dir())
            });

            let folder = folder.expect("the test machine has a home folder");
            assert_eq!(
                got.unwrap(),
                folder.join(".config").join("mailersend"),
                "HOME={home:?}"
            );
        }
    }

    #[test]
    fn app_urls_follow_the_base_url_override() {
        with_config_dir(|| {
            assert_eq!(oauth_token_url(), "https://app.mailersend.com/oauth/token");

            std::env::set_var("MAILERSEND_APP_BASE_URL", "https://branch.example.test/");
            let urls = (
                oauth_authorize_url(),
                oauth_token_url(),
                setup_claim_url(),
                device_code_url(),
            );
            std::env::remove_var("MAILERSEND_APP_BASE_URL");

            assert_eq!(urls.0, "https://branch.example.test/oauth/authorize");
            assert_eq!(urls.1, "https://branch.example.test/oauth/token");
            assert_eq!(urls.2, "https://branch.example.test/agent-setup/claim");
            assert_eq!(urls.3, "https://branch.example.test/oauth/device/code");
        });
    }

    #[test]
    fn setup_run_code_comes_from_the_selected_or_active_profile() {
        let (active, picked, missing) = with_config_dir(|| {
            let mut cfg = Config {
                active_profile: "work".into(),
                ..Config::default()
            };
            for (name, code) in [
                ("work", Some("msr_work")),
                ("side", Some("msr_side")),
                ("old", None),
            ] {
                cfg.profiles.insert(
                    name.into(),
                    Profile {
                        setup_run_code: code.map(str::to_string),
                        ..Profile::default()
                    },
                );
            }
            save(&cfg).unwrap();
            (
                setup_run_code(None),
                setup_run_code(Some("side")),
                (setup_run_code(Some("old")), setup_run_code(Some("nope"))),
            )
        });

        assert_eq!(active.as_deref(), Some("msr_work"));
        assert_eq!(picked.as_deref(), Some("msr_side"));
        assert_eq!(missing, (None, None));
    }

    #[test]
    fn refreshing_the_token_keeps_the_setup_run_code() {
        let mock = Mock::fixed(json!({
            "access_token": "new-access", "refresh_token": "new-refresh", "expires_in": 3600
        }));
        let base = mock.base.clone();

        let (token, saved) = with_config_dir(|| {
            let mut cfg = Config {
                active_profile: "default".into(),
                ..Config::default()
            };
            cfg.profiles.insert(
                "default".into(),
                Profile {
                    oauth_token: Some("old-access".into()),
                    oauth_refresh_token: Some("old-refresh".into()),
                    oauth_expires_at: Some("2020-01-01T00:00:00Z".into()),
                    setup_run_code: Some("msr_run".into()),
                    setup_billing_url: Some("https://app.example.test/billing".into()),
                    ..Profile::default()
                },
            );
            save(&cfg).unwrap();

            std::env::remove_var("MAILERSEND_API_TOKEN");
            std::env::set_var("MAILERSEND_APP_BASE_URL", &base);
            let token = get_token(None);
            std::env::remove_var("MAILERSEND_APP_BASE_URL");
            (token, load().unwrap())
        });

        assert_eq!(token.unwrap(), "new-access");
        let reqs = mock.finish();
        assert_eq!(reqs[0].path(), "/oauth/token");
        let prof = &saved.profiles["default"];
        assert_eq!(prof.oauth_refresh_token.as_deref(), Some("new-refresh"));
        assert_eq!(prof.setup_run_code.as_deref(), Some("msr_run"));
        assert_eq!(
            prof.setup_billing_url.as_deref(),
            Some("https://app.example.test/billing")
        );
    }

    #[test]
    fn billing_url_is_the_saved_one_or_the_app_billing_page() {
        let (saved, fallback) = with_config_dir(|| {
            let mut cfg = Config {
                active_profile: "setup".into(),
                ..Config::default()
            };
            cfg.profiles.insert(
                "setup".into(),
                Profile {
                    setup_billing_url: Some("https://app.example.test/billing".into()),
                    ..Profile::default()
                },
            );
            cfg.profiles.insert("plain".into(), Profile::default());
            save(&cfg).unwrap();

            std::env::set_var("MAILERSEND_APP_BASE_URL", "https://branch.example.test");
            let urls = (setup_billing_url(None), setup_billing_url(Some("plain")));
            std::env::remove_var("MAILERSEND_APP_BASE_URL");
            urls
        });

        assert_eq!(saved, "https://app.example.test/billing");
        assert_eq!(fallback, "https://branch.example.test/billing");
    }
}

#[cfg(test)]
mod scope_tests {
    use super::OAUTH_SCOPES;

    #[test]
    fn oauth_scopes_cover_monitoring_and_whatsapp() {
        let scopes: Vec<&str> = OAUTH_SCOPES.split_whitespace().collect();
        for s in [
            "dmarc_monitoring_full",
            "blocklist_monitoring_full",
            "whatsapp_full",
        ] {
            assert!(scopes.contains(&s), "missing {s}");
        }
        let unique: std::collections::BTreeSet<&str> = scopes.iter().copied().collect();
        assert_eq!(unique.len(), scopes.len(), "a scope is listed twice");
    }
}
