use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde_json::json;

use crate::cli::Ctx;
use crate::config;
use crate::output;
use crate::prompt;

#[derive(Args)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Add a new profile
    #[command(arg_required_else_help = true)]
    Add {
        /// profile name
        name: String,
        /// API token for this profile
        #[arg(long, default_value = "")]
        token: String,
    },
    /// List all profiles
    List,
    /// Switch active profile
    #[command(arg_required_else_help = true)]
    Switch {
        /// profile name
        name: String,
    },
    /// Remove a profile
    #[command(arg_required_else_help = true)]
    Remove {
        /// profile name
        name: String,
    },
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    match cmd.command {
        Sub::Add { name, token } => add(&name, token),
        Sub::List => list(ctx),
        Sub::Switch { name } => switch(&name),
        Sub::Remove { name } => remove(&name),
    }
}

fn add(name: &str, mut token: String) -> Result<()> {
    if token.is_empty() && prompt::is_interactive() {
        token = prompt::input("API Token", "mlsn_...")?;
    }
    if token.is_empty() {
        bail!("--token is required");
    }

    let mut cfg = config::load()?;

    if cfg.profiles.contains_key(name)
        && prompt::is_interactive()
        && !prompt::confirm(&format!("Profile {name:?} already exists. Overwrite?"))?
    {
        return Ok(());
    }

    cfg.profiles.insert(
        name.to_string(),
        config::Profile {
            api_token: Some(token),
            ..Default::default()
        },
    );
    if cfg.active_profile.is_empty() {
        cfg.active_profile = name.to_string();
    }

    config::save(&cfg)?;

    output::success(&format!("Profile {name:?} added."));
    Ok(())
}

fn list(ctx: &Ctx) -> Result<()> {
    let cfg = config::load()?;

    if ctx.json {
        let profiles: Vec<_> = cfg
            .profiles
            .iter()
            .map(|(name, p)| {
                json!({
                    "name": name,
                    "active": *name == cfg.active_profile,
                    "has_token": p.api_token.as_deref().is_some_and(|t| !t.is_empty()),
                    "has_oauth": p.oauth_token.as_deref().is_some_and(|t| !t.is_empty()),
                })
            })
            .collect();
        return output::json(&profiles);
    }

    if cfg.profiles.is_empty() {
        println!("No profiles configured. Run 'mailersend profile add <name>' to create one.");
        return Ok(());
    }

    let rows: Vec<Vec<String>> = cfg
        .profiles
        .iter()
        .map(|(name, p)| {
            let active = if *name == cfg.active_profile { "*" } else { "" };
            let method = if p.oauth_token.as_deref().is_some_and(|t| !t.is_empty()) {
                "oauth"
            } else {
                "token"
            };
            vec![active.to_string(), name.clone(), method.to_string()]
        })
        .collect();

    output::table(&["", "NAME", "METHOD"], &rows);
    Ok(())
}

fn switch(name: &str) -> Result<()> {
    let mut cfg = config::load()?;

    if !cfg.profiles.contains_key(name) {
        bail!("profile {name:?} not found");
    }

    cfg.active_profile = name.to_string();
    config::save(&cfg)?;

    output::success(&format!("Switched to profile: {name}"));
    Ok(())
}

fn remove(name: &str) -> Result<()> {
    let mut cfg = config::load()?;

    if !cfg.profiles.contains_key(name) {
        bail!("profile {name:?} not found");
    }

    if prompt::is_interactive() && !prompt::confirm(&format!("Remove profile {name:?}?"))? {
        return Ok(());
    }

    cfg.profiles.remove(name);
    if cfg.active_profile == name {
        cfg.active_profile = cfg.profiles.keys().next().cloned().unwrap_or_default();
    }

    config::save(&cfg)?;

    output::success(&format!("Profile {name:?} removed."));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::with_config_dir;

    #[test]
    fn add_switch_remove_update_the_config_file() {
        with_config_dir(|| {
            add("work", "mlsn_work".into()).unwrap();
            add("personal", "mlsn_personal".into()).unwrap();

            let cfg = config::load().unwrap();
            assert_eq!(
                cfg.active_profile, "work",
                "the first profile becomes active"
            );
            assert_eq!(
                cfg.profiles["personal"].api_token.as_deref(),
                Some("mlsn_personal")
            );

            switch("personal").unwrap();
            assert_eq!(config::load().unwrap().active_profile, "personal");
            assert!(switch("missing").is_err());

            remove("personal").unwrap();
            let cfg = config::load().unwrap();
            assert!(!cfg.profiles.contains_key("personal"));
            assert_eq!(
                cfg.active_profile, "work",
                "active falls back to what is left"
            );
        });
    }

    #[test]
    fn add_without_token_fails() {
        with_config_dir(|| {
            let err = add("work", String::new()).unwrap_err();
            assert!(err.to_string().contains("--token"));
        });
    }
}
