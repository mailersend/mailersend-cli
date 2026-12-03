# CLAUDE.md

## Project

MailerSend CLI — a Rust CLI and interactive TUI dashboard for the MailerSend API.

Crate: `mailersend` (binary), Rust 2021 edition.

## Build & Test

```bash
cargo build             # debug build
cargo test              # run all tests
cargo build --release   # release binary at target/release/mailersend
```

## Lint & Format

```bash
cargo fmt                                  # format all Rust files
cargo clippy --all-targets -- -D warnings  # lint (used in CI and pre-commit hooks)
```

Always run `cargo fmt` and `cargo clippy` after making changes. CI runs fmt check, clippy, `cargo build`, and `cargo test` on pushes to main and PRs.

## Project Structure

```
src/
  main.rs                   # entry point (restores SIGPIPE, exits with cli::run())
  cli.rs                    # clap root: global flags, Ctx, subcommand dispatch, version
  config.rs                 # YAML config + multi-profile management + OAuth refresh
  api.rs                    # HTTP client: retry, rate-limit, verbose logging, pagination
  envfile.rs                # read/write KEY=value in a dotenv file (--save-to, --env-file)
  http.rs                   # the ureq agent for every request: timeout, proxy, root certificates
  output.rs                 # table/JSON/plain formatters, NO_COLOR support
  prompt.rs                 # interactive prompts (inquire)
  util.rs                   # JSON field extraction (jstr/jint/jpath), domain resolution
  commands/                 # one module per command group (~20 groups)
    email.rs, domain.rs ... # canonical pattern: Cmd (clap::Args) + Sub enum + run(ctx, cmd)
    sms.rs                  # nested SMS groups (messages, numbers, recipients, webhooks)
    setup.rs                # agent setup: step report, test email (API or SMTP), MCP install
  tui/                      # ratatui dashboard
    mod.rs                  # entry: run(ctx), terminal lifecycle + panic hook
    app.rs                  # main app state and event loop
    keys.rs                 # key bindings
    theme.rs                # centralized color palette
    components/             # sidebar, table, statusbar, help, spinner, detail
    views/                  # domains, activity, analytics, messages, suppressions
```

## Key Dependencies

- `clap` — CLI framework (derive)
- `ureq` — blocking HTTP client
- `rustls` + `webpki-roots` + `rustls-native-certs` — TLS with the bundled and the system certificates (no OpenSSL, so the musl build is static)
- `lettre` — SMTP client for `setup test-email --smtp` (rustls, no default features)
- `ratatui` + `crossterm` — TUI framework
- `inquire` — interactive prompts
- `serde` / `serde_json` / `serde_yaml` — config and API payloads

## Architecture Notes

- Command modules follow one canonical pattern: `Cmd` struct deriving `clap::Args` with a `Sub` subcommand enum, plus `run(ctx: &Ctx, cmd: Cmd) -> anyhow::Result<()>`.
- Every HTTP request uses `http::agent(url)`: 30 s timeout, the proxy from `https_proxy`/`http_proxy`/`all_proxy` unless `no_proxy` covers the host, and a root store with the bundled plus the system certificates. A test fails when `ureq::AgentBuilder`, `ureq::get(` or `ureq::post(` appear anywhere else.
- `api::Client` handles retry (3 max, exponential backoff), rate-limit handling (429 + Retry-After), verbose request logging, and `MAILERSEND_API_BASE_URL` override. All endpoints go through it — there is no SDK; responses are `serde_json::Value` and display fields are extracted with `util::jstr`/`jint`/`jpath`.
- `client.request_full` returns an `ApiResponse` with the HTTP status and headers — use it when a command reads a response header (e.g. `email send` reads `x-message-id`) or the status code.
- Config stored at `~/.config/mailersend/config.yaml` with multi-profile support (`$XDG_CONFIG_HOME`, then `$HOME`, then the OS home folder, which is the only one set in PowerShell and cmd). Token resolution: env var `MAILERSEND_API_TOKEN` > `--profile` flag > active profile. OAuth tokens auto-refresh 5 minutes before expiry.
- Agent setup: `auth login --setup-code` claims the code at `{app}/agent-setup/claim` and exchanges the sign-in code at `/oauth/token`. Without a sign-in code (another machine than the browser) it runs the device code flow (`{app}/oauth/device/code` with the run code, then polls `/oauth/token`), which also backs `auth login --method device`. The setup instructions the server prints name CLI commands only (`setup step`, `account approval`, ...), never raw API calls: the agent has no access to the CLI's token. The app host comes from `config::app_base_url()` (`MAILERSEND_APP_BASE_URL` override, for branch envs). The profile is saved only after the user and account are confirmed against the claim. The run code and the billing page from the claim live in the profile (`setup_run_code`, `setup_billing_url`): `setup step` and `setup plan` read them from there, and a token refresh keeps them.
- Credentials never reach the output with `--save-to`: the secret is removed from the response before anything prints it, and `Client::without_body_log()` keeps it out of `--verbose`. Use both for any new command that returns a secret.
- Pagination: `api::fetch_all_paged` (`?page=N&limit=M`, follows `links.next`) is the only pagination scheme in the MailerSend API.
- Domain resolution: `util::resolve_domain_id`/`resolve_domain_name` accept a domain name or a raw domain ID; every `--domain` flag goes through them.
- There is no global `--yes` flag: destructive commands confirm interactively via `prompt::confirm`.
- TUI colors live in `src/tui/theme.rs`. Data loading is non-blocking: background `std::thread` per fetch sending messages over `std::sync::mpsc`.
- Output supports `--json` (prints the raw API response) and respects the `NO_COLOR` env var.
- Version: `Cargo.toml` is authoritative (`CARGO_PKG_VERSION`); `build.rs` stamps the git commit and date into `MAILERSEND_COMMIT`/`MAILERSEND_BUILD_DATE`.

## Release

Release with `just release` (or `just hotfix-release` for a patch), from the Nix dev shell or with `just` and `vesnik` on PATH. Never tag by hand. `just release-plan` shows the next version and notes without changing anything.

1. [vesnik](https://github.com/nklmilojevic/vesnik) (`.vesnik.yaml`) reads the commits since the last tag. A model drafts the release notes and suggests the bump, and you accept them in the review screen.
2. vesnik writes the version into `Cargo.toml` and `Cargo.lock`, commits `chore(release): vX.Y.Z` on main, tags it, pushes both, and publishes the GitHub Release with the notes.
3. The tag push starts `.github/workflows/release.yml` ([cargo-dist](https://opensource.axo.dev/cargo-dist/), `dist-workspace.toml`). It builds native binaries for Linux (glibc and static musl, x86_64 and aarch64)/macOS/Windows, uploads them and the shell/PowerShell installers to the release (`create-release = false`), pushes a Homebrew formula to `mailersend/homebrew-tap`, and runs the `update-flake` job to refresh `flake.nix` hashes.

The tag MUST match the version in `Cargo.toml`, or dist stops with "This workspace doesn't have anything for dist to Release". That is why vesnik, not a person, bumps and tags. `release.yml` is generated by dist 0.32.0 (`dist generate --mode=ci`); regenerate it after changing `dist-workspace.toml`, never hand-edit it. If vesnik pushed the tag but the GitHub Release failed (exit code 4), run `vesnik renote <tag>`, then re-run the failed jobs of `release.yml`.

CI quality gates (`ci.yml`) run on pushes to main and PRs.

## Pre-commit Hooks

Configured via `lefthook.yml`: runs `cargo fmt` (staging fixes) and `cargo clippy --all-targets -- -D warnings` before each commit.
