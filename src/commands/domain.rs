use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::api::{self, Client};
use crate::cli::Ctx;
use crate::output;
use crate::prompt;
use crate::util::{jpath, jstr, parse_duration, resolve_domain_id};

#[derive(Args)]
#[command(
    long_about = "List, create, update, verify, and delete domains in your MailerSend account."
)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// List domains
    List {
        /// maximum number of domains to return (0 = all)
        #[arg(long, default_value_t = 0)]
        limit: u64,
        /// filter by verified status
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        verified: Option<bool>,
    },
    /// Get domain details
    #[command(arg_required_else_help = true)]
    Get {
        /// domain ID or name
        domain_id_or_name: String,
    },
    /// Add a new domain
    Add {
        /// domain name (required)
        #[arg(long, default_value = "")]
        name: String,
        /// custom return path subdomain
        #[arg(long, default_value = "")]
        return_path_subdomain: String,
        /// custom tracking subdomain
        #[arg(long, default_value = "")]
        custom_tracking_subdomain: String,
        /// inbound routing subdomain
        #[arg(long, default_value = "")]
        inbound_routing_subdomain: String,
    },
    /// Delete a domain
    #[command(arg_required_else_help = true)]
    Delete {
        /// domain ID or name
        domain_id_or_name: String,
    },
    /// Update domain settings
    #[command(arg_required_else_help = true)]
    UpdateSettings {
        /// domain ID or name
        domain_id_or_name: String,
        #[command(flatten)]
        settings: Settings,
    },
    /// Show DNS records for a domain
    #[command(arg_required_else_help = true)]
    Dns {
        /// domain ID or name
        domain_id_or_name: String,
    },
    /// Verify a domain
    #[command(arg_required_else_help = true)]
    Verify {
        /// domain ID or name
        domain_id_or_name: String,
        /// keep checking until the domain is verified or the timeout passes
        #[arg(long)]
        wait: bool,
        /// how long --wait keeps checking, like 90s, 5m or 1h
        #[arg(long, default_value = "5m", value_parser = parse_duration)]
        timeout: std::time::Duration,
        /// time between two checks with --wait
        #[arg(long, default_value = "30s", value_parser = parse_interval)]
        interval: std::time::Duration,
    },
    /// Get a link that adds the domain's DNS records at its DNS provider
    #[command(
        arg_required_else_help = true,
        long_about = "Get a link that adds the domain's DNS records at its DNS provider. \
Open it in a browser and sign in to the provider to add the records. Running it again \
before the setup finishes returns the same link, and after a failed setup a new one. \
There is no link when the domain is already verified, when the setup is finished (run \
`domain verify` then), or when the DNS provider does not support automatic setup (add \
the records shown by `domain dns` by hand then)."
    )]
    DnsSetupLink {
        /// domain ID or name
        domain_id_or_name: String,
    },
    /// List recipients a domain has sent to
    #[command(arg_required_else_help = true)]
    Recipients {
        /// domain ID or name
        domain_id_or_name: String,
        /// maximum number of recipients to return (0 = all)
        #[arg(long, default_value_t = 0)]
        limit: u64,
    },
}

fn jbool(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn yes_no(b: bool) -> String {
    if b { "Yes" } else { "No" }.to_string()
}

fn check(b: bool) -> String {
    if b { "\u{2713}" } else { "\u{2717}" }.to_string()
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    let client = ctx.client()?;
    match cmd.command {
        Sub::List { limit, verified } => list(ctx, &client, limit, verified),
        Sub::Get { domain_id_or_name } => get(ctx, &client, &domain_id_or_name),
        Sub::Add {
            name,
            return_path_subdomain,
            custom_tracking_subdomain,
            inbound_routing_subdomain,
        } => add(
            ctx,
            &client,
            &name,
            &[
                ("return_path_subdomain", return_path_subdomain),
                ("custom_tracking_subdomain", custom_tracking_subdomain),
                ("inbound_routing_subdomain", inbound_routing_subdomain),
            ],
        ),
        Sub::Delete { domain_id_or_name } => delete(ctx, &client, &domain_id_or_name),
        Sub::UpdateSettings {
            domain_id_or_name,
            settings,
        } => update_settings(ctx, &client, &domain_id_or_name, settings),
        Sub::Dns { domain_id_or_name } => dns(ctx, &client, &domain_id_or_name),
        Sub::Verify {
            domain_id_or_name,
            wait,
            timeout,
            interval,
        } => verify(
            ctx,
            &client,
            &domain_id_or_name,
            wait.then_some((interval, timeout)),
        ),
        Sub::DnsSetupLink { domain_id_or_name } => dns_setup_link(ctx, &client, &domain_id_or_name),
        Sub::Recipients {
            domain_id_or_name,
            limit,
        } => recipients(ctx, &client, &domain_id_or_name, limit),
    }
}

fn list(ctx: &Ctx, client: &Client, limit: u64, verified: Option<bool>) -> Result<()> {
    let mut query: Vec<(&str, String)> = Vec::new();
    if let Some(v) = verified {
        query.push(("verified", v.to_string()));
    }

    let domains = api::fetch_all_paged(client, "/domains", &query, limit)?;

    if ctx.json {
        return output::json(&domains);
    }

    let rows: Vec<Vec<String>> = domains
        .iter()
        .map(|d| {
            vec![
                jstr(d, "id"),
                jstr(d, "name"),
                yes_no(jbool(d, "is_verified")),
                yes_no(jbool(d, "is_dns_active")),
                jstr(d, "created_at"),
            ]
        })
        .collect();

    output::table(&["ID", "NAME", "VERIFIED", "DNS ACTIVE", "CREATED"], &rows);
    Ok(())
}

fn get(ctx: &Ctx, client: &Client, id_or_name: &str) -> Result<()> {
    let domain_id = resolve_domain_id(client, id_or_name)?;
    let body = client.get(&format!("/domains/{domain_id}"))?;

    if ctx.json {
        return output::json(&body);
    }

    let d = body.get("data").cloned().unwrap_or(Value::Null);
    let rows = vec![
        vec!["ID".to_string(), jstr(&d, "id")],
        vec!["Name".to_string(), jstr(&d, "name")],
        vec!["Verified".to_string(), yes_no(jbool(&d, "is_verified"))],
        vec!["SPF".to_string(), yes_no(jbool(&d, "spf"))],
        vec!["DKIM".to_string(), yes_no(jbool(&d, "dkim"))],
        vec!["Tracking".to_string(), yes_no(jbool(&d, "tracking"))],
        vec!["DNS Active".to_string(), yes_no(jbool(&d, "is_dns_active"))],
        vec!["Created".to_string(), jstr(&d, "created_at")],
        vec!["Updated".to_string(), jstr(&d, "updated_at")],
    ];

    output::table(&["FIELD", "VALUE"], &rows);
    Ok(())
}

fn add(ctx: &Ctx, client: &Client, name: &str, subdomains: &[(&str, String)]) -> Result<()> {
    let name = prompt::require_arg(name, "name", "Domain name")?;

    let mut body = json!({ "name": name });
    for (key, value) in subdomains {
        if !value.is_empty() {
            body[*key] = json!(value);
        }
    }

    let result = client.post("/domains", &body)?;

    if ctx.json {
        return output::json(&result);
    }

    let d = result.get("data").cloned().unwrap_or(Value::Null);
    output::success(&format!(
        "Domain created successfully: {} (ID: {})",
        jstr(&d, "name"),
        jstr(&d, "id")
    ));
    Ok(())
}

fn delete(_ctx: &Ctx, client: &Client, id_or_name: &str) -> Result<()> {
    let domain_id = resolve_domain_id(client, id_or_name)?;
    client.delete(&format!("/domains/{domain_id}"))?;
    output::success(&format!("Domain {id_or_name} deleted successfully."));
    Ok(())
}

/// Flags of `domain update-settings`. Each one is sent only when given.
#[derive(Args, Default)]
struct Settings {
    /// pause sending
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    send_paused: Option<bool>,
    /// track clicks
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    track_clicks: Option<bool>,
    /// track opens
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    track_opens: Option<bool>,
    /// track unsubscribes
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    track_unsubscribe: Option<bool>,
    /// unsubscribe text for HTML emails, must contain {{unsubscribe}}
    #[arg(long)]
    track_unsubscribe_html: Option<String>,
    /// add the HTML unsubscribe text to emails
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    track_unsubscribe_html_enabled: Option<bool>,
    /// unsubscribe text for plain text emails, must contain {{unsubscribe}}
    #[arg(long)]
    track_unsubscribe_plain: Option<String>,
    /// add the plain text unsubscribe text to emails
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    track_unsubscribe_plain_enabled: Option<bool>,
    /// track content
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    track_content: Option<bool>,
    /// enable custom tracking
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    custom_tracking_enabled: Option<bool>,
    /// custom tracking subdomain
    #[arg(long)]
    custom_tracking_subdomain: Option<String>,
    /// set precedence bulk header
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    precedence_bulk: Option<bool>,
    /// ignore duplicated recipients
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    ignore_duplicated_recipients: Option<bool>,
}

impl Settings {
    fn body(self) -> Value {
        let mut body = json!({});
        for (key, value) in [
            ("send_paused", self.send_paused),
            ("track_clicks", self.track_clicks),
            ("track_opens", self.track_opens),
            ("track_unsubscribe", self.track_unsubscribe),
            (
                "track_unsubscribe_html_enabled",
                self.track_unsubscribe_html_enabled,
            ),
            (
                "track_unsubscribe_plain_enabled",
                self.track_unsubscribe_plain_enabled,
            ),
            ("track_content", self.track_content),
            ("custom_tracking_enabled", self.custom_tracking_enabled),
            ("precedence_bulk", self.precedence_bulk),
            (
                "ignore_duplicated_recipients",
                self.ignore_duplicated_recipients,
            ),
        ] {
            if let Some(v) = value {
                body[key] = json!(v);
            }
        }
        for (key, value) in [
            ("track_unsubscribe_html", self.track_unsubscribe_html),
            ("track_unsubscribe_plain", self.track_unsubscribe_plain),
            ("custom_tracking_subdomain", self.custom_tracking_subdomain),
        ] {
            if let Some(v) = value.filter(|v| !v.is_empty()) {
                body[key] = json!(v);
            }
        }
        body
    }
}

fn update_settings(ctx: &Ctx, client: &Client, id_or_name: &str, settings: Settings) -> Result<()> {
    let body = settings.body();
    if body.as_object().is_some_and(|o| o.is_empty()) {
        bail!("no settings flags provided; use --help to see available options");
    }
    let domain_id = resolve_domain_id(client, id_or_name)?;

    let result = client.put(&format!("/domains/{domain_id}/settings"), &body)?;

    if ctx.json {
        return output::json(&result);
    }

    let d = result.get("data").cloned().unwrap_or(Value::Null);
    output::success(&format!(
        "Domain settings updated for {} (ID: {}).",
        jstr(&d, "name"),
        jstr(&d, "id")
    ));
    Ok(())
}

fn dns(ctx: &Ctx, client: &Client, id_or_name: &str) -> Result<()> {
    let domain_id = resolve_domain_id(client, id_or_name)?;
    let body = client.get(&format!("/domains/{domain_id}/dns-records"))?;

    if ctx.json {
        return output::json(&body);
    }

    let d = body.get("data").cloned().unwrap_or(Value::Null);
    output::table(&["RECORD", "HOSTNAME", "TYPE", "VALUE"], &dns_rows(&d));
    Ok(())
}

// The legacy single `dkim` record comes back with null values; DKIM is the
// two CNAMEs `dkim_ms1` and `dkim_ms2`. Records without a hostname (custom
// tracking or inbound routing turned off) are skipped.
fn dns_rows(d: &Value) -> Vec<Vec<String>> {
    const RECORDS: [(&str, &str); 6] = [
        ("SPF", "spf"),
        ("DKIM 1", "dkim_ms1"),
        ("DKIM 2", "dkim_ms2"),
        ("Return Path", "return_path"),
        ("Custom Tracking", "custom_tracking"),
        ("Inbound Routing", "inbound_routing"),
    ];
    RECORDS
        .iter()
        .filter_map(|(label, key)| {
            let hostname = jpath(d, &format!("{key}.hostname"));
            if hostname.is_empty() {
                return None;
            }
            let mut value = jpath(d, &format!("{key}.value"));
            let priority = jpath(d, &format!("{key}.priority"));
            if !priority.is_empty() {
                value = format!("{priority} {value}");
            }
            Some(vec![
                label.to_string(),
                hostname,
                jpath(d, &format!("{key}.type")),
                value,
            ])
        })
        .collect()
}

fn verify(
    ctx: &Ctx,
    client: &Client,
    id_or_name: &str,
    wait: Option<(std::time::Duration, std::time::Duration)>,
) -> Result<()> {
    let domain_id = resolve_domain_id(client, id_or_name)?;
    let body = match wait {
        Some((every, limit)) => wait_verified(client, &domain_id, every, limit)?,
        None => client.get(&format!("/domains/{domain_id}/verify"))?,
    };

    if ctx.json {
        return output::json(&body);
    }

    let d = body.get("data").cloned().unwrap_or(Value::Null);
    let rows = vec![
        vec!["DKIM".to_string(), check(jbool(&d, "dkim"))],
        vec!["SPF".to_string(), check(jbool(&d, "spf"))],
        vec!["MX".to_string(), check(jbool(&d, "mx"))],
        vec!["Tracking".to_string(), check(jbool(&d, "tracking"))],
        vec!["CNAME".to_string(), check(jbool(&d, "cname"))],
        vec![
            "Return Path CNAME".to_string(),
            check(jbool(&d, "rp_cname")),
        ],
    ];

    output::table(&["RECORD", "STATUS"], &rows);
    Ok(())
}

fn dns_setup_link(ctx: &Ctx, client: &Client, id_or_name: &str) -> Result<()> {
    let domain_id = resolve_domain_id(client, id_or_name)?;
    let body = client.post(&format!("/domains/{domain_id}/dns-setup-link"), &json!({}))?;

    if ctx.json {
        return output::json(&body);
    }

    for line in dns_setup_link_lines(&body) {
        println!("{line}");
    }
    Ok(())
}

// The link goes on a line of its own so a script or an agent can take it as is.
// No link means the domain is already verified, the setup is finished, or the
// provider is not supported, and the message says which.
fn dns_setup_link_lines(body: &Value) -> Vec<String> {
    [jpath(body, "data.link"), jstr(body, "message")]
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect()
}

/// A wait between two checks: a duration of at least one second.
fn parse_interval(value: &str) -> Result<std::time::Duration, String> {
    match parse_duration(value)? {
        d if d < std::time::Duration::from_secs(1) => {
            Err("the interval must be at least 1s".to_string())
        }
        d => Ok(d),
    }
}

/// Runs the DNS check until the domain is verified, for at most `limit`.
/// Returns the last check. Progress goes to stderr so `--json` stays clean.
fn wait_verified(
    client: &Client,
    domain_id: &str,
    every: std::time::Duration,
    limit: std::time::Duration,
) -> Result<Value> {
    // The records a domain needs to be verified. MX and tracking are optional.
    const REQUIRED: [(&str, &str); 3] = [
        ("DKIM", "dkim"),
        ("SPF", "spf"),
        ("Return Path CNAME", "rp_cname"),
    ];
    let start = std::time::Instant::now();
    loop {
        // The verify call runs the DNS check, the domain says if it was enough.
        let body = client.get(&format!("/domains/{domain_id}/verify"))?;
        let domain = client.get(&format!("/domains/{domain_id}"))?;
        if jbool(&domain["data"], "is_verified") {
            return Ok(body);
        }

        let failing: Vec<&str> = REQUIRED
            .iter()
            .filter(|(_, key)| !jbool(&body["data"], key))
            .map(|(label, _)| *label)
            .collect();
        let failing = if failing.is_empty() {
            String::new()
        } else {
            format!(" Still failing: {}.", failing.join(", "))
        };
        if start.elapsed() >= limit {
            let name = Some(jpath(&domain, "data.name"))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| domain_id.to_string());
            bail!(
                "{name} is not verified after {}.{failing} DNS changes can take a while to \
show up, run the command again later.",
                fmt_wait(limit)
            );
        }
        eprintln!("Waiting for DNS...{failing}");
        std::thread::sleep(every);
    }
}

fn fmt_wait(d: std::time::Duration) -> String {
    match d.as_secs() {
        s if s >= 60 && s % 60 == 0 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

fn fetch_domain_recipients(client: &Client, id_or_name: &str, limit: u64) -> Result<Vec<Value>> {
    let domain_id = resolve_domain_id(client, id_or_name)?;
    api::fetch_all_paged(
        client,
        &format!("/domains/{domain_id}/recipients"),
        &[],
        limit,
    )
}

fn recipients(ctx: &Ctx, client: &Client, id_or_name: &str, limit: u64) -> Result<()> {
    let items = fetch_domain_recipients(client, id_or_name, limit)?;

    if ctx.json {
        return output::json(&items);
    }

    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|r| vec![jstr(r, "id"), jstr(r, "email"), jstr(r, "created_at")])
        .collect();
    output::table(&["ID", "EMAIL", "CREATED AT"], &rows);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::JoinHandle;

    struct Captured {
        method: String,
        url: String,
        auth: String,
        body: String,
    }

    fn mock(response: Value) -> (Client, JoinHandle<Captured>) {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind mock server");
        let addr = format!("http://{}", server.server_addr());
        let handle = std::thread::spawn(move || {
            let mut req = server.recv().expect("receive request");
            let mut body = String::new();
            req.as_reader()
                .read_to_string(&mut body)
                .expect("read body");
            let cap = Captured {
                method: req.method().to_string(),
                url: req.url().to_string(),
                auth: req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Authorization"))
                    .map(|h| h.value.to_string())
                    .unwrap_or_default(),
                body,
            };
            let resp = tiny_http::Response::from_string(response.to_string()).with_header(
                tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                    .expect("header"),
            );
            req.respond(resp).expect("respond");
            cap
        });
        let client = crate::testutil::local_client(&addr);
        (client, handle)
    }

    fn test_ctx(json: bool) -> Ctx {
        Ctx {
            profile: None,
            verbose: false,
            json,
        }
    }

    fn list_response() -> Value {
        json!({
            "data": [
                {
                    "id": "domain-id-1",
                    "name": "example.com",
                    "is_verified": true,
                    "is_dns_active": true,
                    "created_at": "2024-01-01T00:00:00Z",
                    "updated_at": "2024-01-02T00:00:00Z"
                },
                {
                    "id": "domain-id-2",
                    "name": "test.com",
                    "is_verified": false,
                    "is_dns_active": false,
                    "created_at": "2024-02-01T00:00:00Z",
                    "updated_at": "2024-02-02T00:00:00Z"
                }
            ],
            "links": {"first": "", "last": "", "prev": "", "next": ""},
            "meta": {"current_page": 1, "last_page": 1, "per_page": 25, "total": 2}
        })
    }

    #[test]
    fn list_hits_domains_endpoint() {
        let (client, server) = mock(list_response());

        list(&test_ctx(false), &client, 0, None).expect("list");

        let cap = server.join().expect("server thread");
        assert_eq!(cap.method, "GET");
        assert_eq!(cap.url.split('?').next().unwrap(), "/domains");
        assert_eq!(cap.auth, "Bearer test-token");
    }

    #[test]
    fn get_hits_domain_endpoint() {
        let (client, server) = mock(json!({
            "data": {
                "id": "domain-id-1",
                "name": "example.com",
                "is_verified": true,
                "is_dns_active": true,
                "dkim": true,
                "spf": true,
                "tracking": false,
                "created_at": "2024-01-01T00:00:00Z",
                "updated_at": "2024-01-02T00:00:00Z"
            }
        }));

        // An ID (no dot) skips domain resolution.
        get(&test_ctx(false), &client, "domain-id-1").expect("get");

        let cap = server.join().expect("server thread");
        assert_eq!(cap.method, "GET");
        assert_eq!(cap.url, "/domains/domain-id-1");
    }

    #[test]
    fn add_posts_domain_body() {
        let (client, server) = mock(json!({
            "data": {"id": "new-domain-id", "name": "newdomain.com"}
        }));

        add(
            &test_ctx(false),
            &client,
            "newdomain.com",
            &[
                ("return_path_subdomain", "rp".to_string()),
                ("custom_tracking_subdomain", String::new()),
                ("inbound_routing_subdomain", "in".to_string()),
            ],
        )
        .expect("add");

        let cap = server.join().expect("server thread");
        assert_eq!(cap.method, "POST");
        assert_eq!(cap.url, "/domains");
        let body: Value = serde_json::from_str(&cap.body).expect("json body");
        assert_eq!(body["name"], "newdomain.com");
        assert_eq!(body["return_path_subdomain"], "rp");
        assert_eq!(body["inbound_routing_subdomain"], "in");
        assert!(
            body.get("custom_tracking_subdomain").is_none(),
            "an empty subdomain is left out: {body}"
        );
    }

    #[test]
    fn list_json_output_succeeds() {
        let (client, server) = mock(json!({
            "data": [{"id": "d1", "name": "example.com"}],
            "links": {"first": "", "last": "", "prev": "", "next": ""},
            "meta": {"current_page": 1, "last_page": 1, "per_page": 25, "total": 1}
        }));

        list(&test_ctx(true), &client, 0, None).expect("list --json");
        server.join().expect("server thread");
    }

    #[test]
    fn dns_rows_show_both_dkim_cnames_and_skip_legacy_and_empty() {
        let d = json!({
            "spf": {"hostname": "ex.com", "type": "TXT", "value": "v=spf1 include:_spf.mailersend.net -all"},
            "dkim_ms1": {"hostname": "ms1._domainkey.ex.com", "type": "CNAME", "value": "ms1._domainkey.mailersend.net"},
            "dkim_ms2": {"hostname": "ms2._domainkey.ex.com", "type": "CNAME", "value": "ms2._domainkey.mailersend.net"},
            "dkim": {"hostname": null, "type": null, "value": null},
            "return_path": {"hostname": "mta.ex.com", "type": "CNAME", "value": "mailersend.net"},
            "custom_tracking": {"hostname": null, "type": null, "value": null},
            "inbound_routing": {"hostname": "inbound.ex.com", "type": "MX", "value": "inbound.mailersend.net", "priority": "10"}
        });

        let rows = dns_rows(&d);
        let labels: Vec<&str> = rows.iter().map(|r| r[0].as_str()).collect();
        assert_eq!(
            labels,
            vec!["SPF", "DKIM 1", "DKIM 2", "Return Path", "Inbound Routing"]
        );
        assert_eq!(rows[1][1], "ms1._domainkey.ex.com");
        assert_eq!(rows[2][3], "ms2._domainkey.mailersend.net");
        assert_eq!(rows[4][3], "10 inbound.mailersend.net");
    }

    #[test]
    fn recipients_resolves_name_and_lists_domain_recipients() {
        let mock = crate::testutil::Mock::start(|path| {
            if path == "/domains" {
                json!({"data": [{"id": "dom-1", "name": "example.com"}], "links": {"next": null}})
            } else {
                json!({"data": [{"id": "r1", "email": "a@x.com"}], "links": {"next": null}})
            }
        });

        let items = fetch_domain_recipients(&mock.client, "example.com", 0).unwrap();

        let reqs = mock.finish();
        assert_eq!(items.len(), 1);
        assert_eq!(reqs.last().unwrap().path(), "/domains/dom-1/recipients");
    }

    #[test]
    fn settings_body_has_unsubscribe_texts_and_only_given_flags() {
        let body = Settings {
            track_unsubscribe_html: Some("<p><a href=\"{{unsubscribe}}\">Leave</a></p>".into()),
            track_unsubscribe_html_enabled: Some(true),
            track_unsubscribe_plain_enabled: Some(false),
            track_opens: Some(false),
            ..Settings::default()
        }
        .body();
        assert_eq!(
            body,
            json!({
                "track_opens": false,
                "track_unsubscribe_html_enabled": true,
                "track_unsubscribe_plain_enabled": false,
                "track_unsubscribe_html": "<p><a href=\"{{unsubscribe}}\">Leave</a></p>"
            })
        );
        assert_eq!(Settings::default().body(), json!({}));
    }

    fn dns_setup_link_response(link: Value, message: &str) -> Value {
        json!({
            "data": {"link": link, "supported": true, "setup_status": "not_started"},
            "message": message
        })
    }

    #[test]
    fn dns_setup_link_resolves_the_name_and_posts_an_empty_body() {
        let mock = crate::testutil::Mock::start(|path| {
            if path == "/domains" {
                json!({"data": [{"id": "dom-1", "name": "example.com"}], "links": {"next": null}})
            } else {
                dns_setup_link_response(
                    json!("https://app.goentri.com/share/abc"),
                    "Open the link to finish the DNS setup.",
                )
            }
        });

        dns_setup_link(&test_ctx(false), &mock.client, "example.com").expect("dns-setup-link");

        let reqs = mock.finish();
        let req = reqs.last().unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path(), "/domains/dom-1/dns-setup-link");
        assert_eq!(req.json(), json!({}));
    }

    #[test]
    fn dns_setup_link_prints_the_link_on_its_own_line_then_the_message() {
        let body = dns_setup_link_response(
            json!("https://app.goentri.com/share/abc"),
            "Open the link to finish the DNS setup.",
        );

        assert_eq!(
            dns_setup_link_lines(&body),
            vec![
                "https://app.goentri.com/share/abc",
                "Open the link to finish the DNS setup.",
            ]
        );
    }

    #[test]
    fn dns_setup_link_without_a_link_prints_only_the_message() {
        let (client, server) = mock(dns_setup_link_response(
            Value::Null,
            "The domain is already verified.",
        ));

        dns_setup_link(&test_ctx(false), &client, "domain-id-1").expect("no link is not an error");
        server.join().expect("server thread");

        for message in [
            "The domain is already verified.",
            "The DNS setup is finished. Check the domain verification status.",
            "The domain's DNS provider does not support automatic setup. Add the DNS records manually.",
        ] {
            let body = dns_setup_link_response(Value::Null, message);
            assert_eq!(dns_setup_link_lines(&body), vec![message]);
        }
    }

    #[test]
    fn dns_setup_link_json_output_succeeds() {
        let (client, server) = mock(dns_setup_link_response(
            json!("https://app.goentri.com/share/abc"),
            "Open the link to finish the DNS setup.",
        ));

        dns_setup_link(&test_ctx(true), &client, "domain-id-1").expect("dns-setup-link --json");

        let cap = server.join().expect("server thread");
        assert_eq!(cap.method, "POST");
        assert_eq!(cap.url, "/domains/domain-id-1/dns-setup-link");
    }

    #[test]
    fn dns_setup_link_unavailable_is_an_error_and_not_retried() {
        let mock = crate::testutil::Mock::scripted(|_| {
            crate::testutil::Reply::status(
                503,
                json!({"message": "Automatic DNS setup is unavailable right now. Add the DNS records manually."}),
            )
        });

        let err = dns_setup_link(&test_ctx(false), &mock.client, "domain-id-1")
            .expect_err("503 is an error");

        assert_eq!(mock.finish().len(), 1);
        assert!(
            err.to_string().contains("unavailable right now"),
            "the API message reaches the user: {err}"
        );
    }

    fn verify_mock(verified_after: usize) -> crate::testutil::Mock {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let checks = std::sync::Arc::new(AtomicUsize::new(0));
        crate::testutil::Mock::start(move |path| {
            if path.ends_with("/verify") {
                let n = checks.fetch_add(1, Ordering::SeqCst) + 1;
                let ok = n >= verified_after;
                return json!({
                    "message": "checked",
                    "data": {"dkim": ok, "spf": ok, "mx": false, "tracking": false,
                             "cname": false, "rp_cname": true}
                });
            }
            let ok = checks.load(Ordering::SeqCst) >= verified_after;
            json!({"data": {"id": "d-1", "name": "example.com", "is_verified": ok}})
        })
    }

    #[test]
    fn wait_verified_checks_until_the_domain_is_verified() {
        let mock = verify_mock(3);

        let body = wait_verified(
            &mock.client,
            "d-1",
            std::time::Duration::from_millis(1),
            std::time::Duration::from_secs(60),
        )
        .unwrap();

        assert_eq!(body["data"]["dkim"], true);
        let paths: Vec<String> = mock.finish().iter().map(|r| r.path().to_string()).collect();
        assert_eq!(
            paths,
            [
                "/domains/d-1/verify",
                "/domains/d-1",
                "/domains/d-1/verify",
                "/domains/d-1",
                "/domains/d-1/verify",
                "/domains/d-1"
            ]
        );
    }

    #[test]
    fn wait_verified_times_out_with_the_records_that_still_fail() {
        let mock = verify_mock(usize::MAX);

        let err = wait_verified(
            &mock.client,
            "d-1",
            std::time::Duration::from_millis(1),
            std::time::Duration::ZERO,
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("example.com is not verified"), "{err}");
        // Optional records (MX, tracking) are not what blocks the verification.
        assert!(err.contains("Still failing: DKIM, SPF."), "{err}");
        assert_eq!(mock.finish().len(), 2, "one round, then give up");
    }

    #[test]
    fn verify_takes_wait_with_a_timeout_and_an_interval() {
        use clap::Parser;
        #[derive(Parser)]
        struct Wrap {
            #[command(flatten)]
            cmd: Cmd,
        }
        let parsed = Wrap::try_parse_from([
            "x",
            "verify",
            "example.com",
            "--wait",
            "--timeout",
            "2m",
            "--interval",
            "10s",
        ])
        .unwrap();
        match parsed.cmd.command {
            Sub::Verify {
                wait,
                timeout,
                interval,
                ..
            } => {
                assert!(wait);
                assert_eq!(timeout.as_secs(), 120);
                assert_eq!(interval.as_secs(), 10);
            }
            _ => panic!("not verify"),
        }
        assert!(Wrap::try_parse_from(["x", "verify", "example.com", "--timeout", "soon"]).is_err());
    }

    // Two requests per round with no pause would run into the rate limit.
    #[test]
    fn verify_refuses_an_interval_of_zero() {
        use clap::Parser;
        #[derive(Parser)]
        struct Wrap {
            #[command(flatten)]
            cmd: Cmd,
        }
        let args = |interval: &'static str| {
            [
                "x",
                "verify",
                "example.com",
                "--wait",
                "--interval",
                interval,
            ]
        };

        for zero in ["0", "0s", "0m"] {
            let err = Wrap::try_parse_from(args(zero))
                .err()
                .expect(zero)
                .to_string();
            assert!(err.contains("at least 1s"), "{zero}: {err}");
        }
        assert!(Wrap::try_parse_from(args("1s")).is_ok());
    }
}
