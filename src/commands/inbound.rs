use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::api::{self, Client};
use crate::cli::Ctx;
use crate::output;
use crate::prompt;
use crate::util::{jint, jstr, resolve_domain_id};

const COMPARERS: [&str; 8] = [
    "equal",
    "not-equal",
    "contains",
    "not-contains",
    "starts-with",
    "ends-with",
    "not-starts-with",
    "not-ends-with",
];
const MAX_FILTERS: usize = 5;

#[derive(Args)]
#[command(
    long_about = "List, view, create, update, and delete inbound routes.\n\n\
Filters: --catch-filter and --match-filter take COMPARER:VALUE, and --match-filter \
takes HEADER:COMPARER:VALUE with --match-filter-type match_header. Comparers: equal, \
not-equal, contains, not-contains, starts-with, ends-with, not-starts-with, not-ends-with. \
Up to 5 of each."
)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// List inbound routes
    List {
        /// maximum number of routes to return (0 = all)
        #[arg(long, default_value_t = 0)]
        limit: u64,
        /// domain name or ID (required)
        #[arg(long, default_value = "")]
        domain: String,
    },
    /// Get inbound route details
    #[command(arg_required_else_help = true)]
    Get {
        /// inbound route ID
        inbound_id: String,
    },
    /// Create an inbound route
    Create {
        /// domain name or ID (required)
        #[arg(long, default_value = "")]
        domain: String,
        #[command(flatten)]
        route: Route,
    },
    /// Update an inbound route; flags you leave out keep their stored values
    #[command(arg_required_else_help = true)]
    Update {
        /// inbound route ID
        inbound_id: String,
        #[command(flatten)]
        route: Route,
    },
    /// Delete an inbound route
    #[command(arg_required_else_help = true)]
    Delete {
        /// inbound route ID
        inbound_id: String,
    },
}

/// Route fields shared by create and update.
#[derive(Args, Default)]
struct Route {
    /// route name (required on create)
    #[arg(long)]
    name: Option<String>,
    /// receive on your own inbound domain (default on create: true)
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    domain_enabled: Option<bool>,
    /// inbound domain, must end with the domain name (when domain-enabled)
    #[arg(long)]
    inbound_domain: Option<String>,
    /// priority 0 to 100, 0 is most important (when domain-enabled; default 100)
    #[arg(long)]
    inbound_priority: Option<i64>,
    /// catch filter type (catch_all, catch_recipient)
    #[arg(long)]
    catch_filter_type: Option<String>,
    /// recipient filter COMPARER:VALUE for catch_recipient; repeat up to 5
    #[arg(long, value_name = "COMPARER:VALUE")]
    catch_filter: Vec<String>,
    /// with catch_recipient: all filters must match, or one (all, one)
    #[arg(long)]
    catch_type: Option<String>,
    /// match filter type (match_all, match_sender, match_domain, match_header; required on create)
    #[arg(long)]
    match_filter_type: Option<String>,
    /// match filter COMPARER:VALUE, or HEADER:COMPARER:VALUE for match_header; repeat up to 5
    #[arg(long, value_name = "[HEADER:]COMPARER:VALUE")]
    match_filter: Vec<String>,
    /// all match filters must match, or one (all, one)
    #[arg(long)]
    match_type: Option<String>,
    /// forward attachments (--include-attachments=false drops them)
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    include_attachments: Option<bool>,
    /// forwards as type:value, e.g. 'webhook:https://example.com' or 'email:a@b.com' (required on create)
    #[arg(long, value_delimiter = ',')]
    forwards: Vec<String>,
}

/// Converts "type:value" strings into forward filter objects. Without a
/// colon (or for http(s) URLs) the type defaults to "webhook".
fn parse_forwards(raw: &[String]) -> Vec<Value> {
    raw.iter()
        .map(|s| match s.find(':') {
            Some(idx) if idx > 0 && !s.starts_with("http") => {
                json!({"type": &s[..idx], "value": &s[idx + 1..]})
            }
            _ => json!({"type": "webhook", "value": s}),
        })
        .collect()
}

/// Parses COMPARER:VALUE, or HEADER:COMPARER:VALUE when `with_key`.
fn parse_filters(raw: &[String], flag: &str, with_key: bool) -> Result<Vec<Value>> {
    if raw.len() > MAX_FILTERS {
        bail!(
            "--{flag} takes at most {MAX_FILTERS} filters, got {}",
            raw.len()
        );
    }
    raw.iter()
        .map(|s| {
            let (key, rest) = if with_key {
                match s.split_once(':') {
                    Some((k, r)) if !k.is_empty() => (Some(k), r),
                    _ => bail!("--{flag} {s:?}: use HEADER:COMPARER:VALUE"),
                }
            } else {
                (None, s.as_str())
            };
            let Some((comparer, value)) = rest.split_once(':') else {
                bail!("--{flag} {s:?}: use COMPARER:VALUE");
            };
            if !COMPARERS.contains(&comparer) {
                bail!(
                    "--{flag} {s:?}: unknown comparer {comparer:?}, use one of {}",
                    COMPARERS.join(", ")
                );
            }
            let mut f = json!({ "comparer": comparer, "value": value });
            if let Some(k) = key {
                f["key"] = json!(k);
            }
            Ok(f)
        })
        .collect()
}

fn filter(kind: &str, filters: Vec<Value>) -> Value {
    let mut f = json!({ "type": kind });
    if !filters.is_empty() {
        f["filters"] = json!(filters);
    }
    f
}

fn create_body(domain_id: &str, r: Route) -> Result<Value> {
    let Some(name) = r.name.filter(|n| !n.is_empty()) else {
        bail!("--name is required");
    };
    let Some(match_type) = r.match_filter_type.filter(|t| !t.is_empty()) else {
        bail!("--match-filter-type is required");
    };
    if r.forwards.is_empty() {
        bail!("--forwards is required");
    }
    let enabled = r.domain_enabled.unwrap_or(true);

    let match_filters = parse_filters(
        &r.match_filter,
        "match-filter",
        match_type == "match_header",
    )?;
    let mut body = json!({
        "domain_id": domain_id,
        "name": name,
        "domain_enabled": enabled,
        "match_filter": filter(&match_type, match_filters),
        "forwards": parse_forwards(&r.forwards),
    });
    if let Some(v) = r.inbound_domain.filter(|v| !v.is_empty()) {
        body["inbound_domain"] = json!(v);
    }
    // The API requires a priority with an inbound domain; 100 is the lowest.
    match r.inbound_priority {
        Some(p) => body["inbound_priority"] = json!(p),
        None if enabled => body["inbound_priority"] = json!(100),
        None => {}
    }
    if let Some(kind) = r.catch_filter_type.filter(|t| !t.is_empty()) {
        let filters = parse_filters(&r.catch_filter, "catch-filter", false)?;
        body["catch_filter"] = filter(&kind, filters);
    } else if !r.catch_filter.is_empty() {
        bail!("--catch-filter needs --catch-filter-type catch_recipient");
    }
    for (key, value) in [("catch_type", r.catch_type), ("match_type", r.match_type)] {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            body[key] = json!(v);
        }
    }
    if let Some(v) = r.include_attachments {
        body["include_attachments"] = json!(v);
    }
    Ok(body)
}

/// The stored catch or match filter of a route: its type and the filters
/// of that type. GET returns both kinds in one `filters` list.
fn stored_filter(d: &Value, prefix: &str) -> (Option<String>, Vec<Value>) {
    let mut kind = None;
    let mut filters = Vec::new();
    for f in d["filters"].as_array().into_iter().flatten() {
        let t = jstr(f, "type");
        if !t.starts_with(prefix) {
            continue;
        }
        kind = Some(t);
        let comparer = jstr(f, "comparer");
        if comparer.is_empty() {
            continue;
        }
        let mut out = json!({ "comparer": comparer, "value": jstr(f, "value") });
        let key = jstr(f, "key");
        if !key.is_empty() {
            out["key"] = json!(key);
        }
        filters.push(out);
    }
    (kind, filters)
}

/// New filter list: the given flags, nothing when the type changed, or the
/// stored filters.
fn merge_filter(
    stored: (Option<String>, Vec<Value>),
    new_type: Option<String>,
    raw: &[String],
    flag: &str,
    with_key: impl Fn(&str) -> bool,
) -> Result<Option<Value>> {
    let (stored_type, stored_filters) = stored;
    let changed = new_type.is_some() && new_type != stored_type;
    let Some(kind) = new_type.or(stored_type) else {
        if !raw.is_empty() {
            bail!("--{flag} needs a filter type");
        }
        return Ok(None);
    };
    let filters = if !raw.is_empty() {
        parse_filters(raw, flag, with_key(&kind))?
    } else if changed {
        Vec::new()
    } else {
        stored_filters
    };
    Ok(Some(filter(&kind, filters)))
}

/// PUT replaces the route and resets catch_type and match_type to "all"
/// when they are left out, so every stored value is sent back.
fn update_body(current: &Value, r: Route) -> Result<Value> {
    let d = &current["data"];
    let name = r.name.unwrap_or_else(|| jstr(d, "name"));
    let enabled = r
        .domain_enabled
        .unwrap_or_else(|| d["enabled"].as_bool().unwrap_or(false));
    let forwards: Vec<Value> = if r.forwards.is_empty() {
        d["forwards"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| json!({ "type": jstr(f, "type"), "value": jstr(f, "value") }))
            .collect()
    } else {
        parse_forwards(&r.forwards)
    };

    let match_filter = merge_filter(
        stored_filter(d, "match_"),
        r.match_filter_type,
        &r.match_filter,
        "match-filter",
        |t| t == "match_header",
    )?
    .unwrap_or_else(|| filter("match_all", Vec::new()));
    let catch_filter = merge_filter(
        stored_filter(d, "catch_"),
        r.catch_filter_type,
        &r.catch_filter,
        "catch-filter",
        |_| false,
    )?;

    let mut body = json!({
        "name": name,
        "domain_enabled": enabled,
        "match_filter": match_filter,
        "forwards": forwards,
    });
    if let Some(c) = catch_filter {
        body["catch_filter"] = c;
    }
    let inbound_domain = r.inbound_domain.unwrap_or_else(|| jstr(d, "domain"));
    if !inbound_domain.is_empty() {
        body["inbound_domain"] = json!(inbound_domain);
    }
    let priority = r
        .inbound_priority
        .or_else(|| d.get("priority").and_then(Value::as_i64));
    if let Some(p) = priority.filter(|_| enabled) {
        body["inbound_priority"] = json!(p);
    }
    for (key, value) in [("catch_type", r.catch_type), ("match_type", r.match_type)] {
        let v = value.unwrap_or_else(|| jstr(d, key));
        if !v.is_empty() {
            body[key] = json!(v);
        }
    }
    // Left out, the API keeps the stored value.
    if let Some(v) = r.include_attachments {
        body["include_attachments"] = json!(v);
    }
    Ok(body)
}

fn jbool(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn yes_no(b: bool) -> String {
    if b { "Yes" } else { "No" }.to_string()
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    let client = ctx.client()?;
    match cmd.command {
        Sub::List { limit, domain } => list(ctx, &client, limit, &domain),
        Sub::Get { inbound_id } => get(ctx, &client, &inbound_id),
        Sub::Create { domain, mut route } => {
            let domain = prompt::require_arg(&domain, "domain", "Domain name or ID")?;
            let domain_id = resolve_domain_id(&client, &domain)?;
            route.name = Some(prompt::require_arg(
                route.name.as_deref().unwrap_or_default(),
                "name",
                "Route name",
            )?);
            route.match_filter_type = Some(prompt::require_arg(
                route.match_filter_type.as_deref().unwrap_or_default(),
                "match-filter-type",
                "Match filter type (match_all, match_sender, match_domain, match_header)",
            )?);
            route.forwards = prompt::require_slice_arg(
                &route.forwards,
                "forwards",
                "Forwards (type:value pairs)",
            )?;
            let result = client.post("/inbound", &create_body(&domain_id, route)?)?;
            if ctx.json {
                return output::json(&result);
            }
            output::success(&format!(
                "Inbound route created successfully. ID: {}",
                jstr(&result["data"], "id")
            ));
            Ok(())
        }
        Sub::Update { inbound_id, route } => {
            let current = client
                .get(&format!("/inbound/{inbound_id}"))
                .map_err(|e| anyhow::anyhow!("failed to fetch current route: {e}"))?;
            let body = update_body(&current, route)?;
            let result = client.put(&format!("/inbound/{inbound_id}"), &body)?;
            if ctx.json {
                return output::json(&result);
            }
            output::success(&format!("Inbound route {inbound_id} updated successfully."));
            Ok(())
        }
        Sub::Delete { inbound_id } => delete(ctx, &client, &inbound_id),
    }
}

fn list(ctx: &Ctx, client: &Client, limit: u64, domain: &str) -> Result<()> {
    let domain = prompt::require_arg(domain, "domain", "Domain name or ID")?;
    let domain_id = resolve_domain_id(client, &domain)?;

    let items = api::fetch_all_paged(client, "/inbound", &[("domain_id", domain_id)], limit)?;

    if ctx.json {
        return output::json(&items);
    }

    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|i| vec![jstr(i, "id"), jstr(i, "name")])
        .collect();

    output::table(&["ID", "NAME"], &rows);
    Ok(())
}

fn describe_filters(d: &Value) -> String {
    d["filters"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| {
            let parts: Vec<String> = ["type", "key", "comparer", "value"]
                .iter()
                .map(|k| jstr(f, k))
                .filter(|v| !v.is_empty())
                .collect();
            parts.join(" ")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn get(ctx: &Ctx, client: &Client, inbound_id: &str) -> Result<()> {
    let body = client.get(&format!("/inbound/{inbound_id}"))?;

    if ctx.json {
        return output::json(&body);
    }

    let d = body.get("data").cloned().unwrap_or(Value::Null);
    let forwards = d["forwards"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| format!("{} {}", jstr(f, "type"), jstr(f, "value")))
        .collect::<Vec<_>>()
        .join(", ");
    let rows = vec![
        vec!["ID".to_string(), jstr(&d, "id")],
        vec!["Name".to_string(), jstr(&d, "name")],
        vec!["Address".to_string(), jstr(&d, "address")],
        vec!["Domain Enabled".to_string(), yes_no(jbool(&d, "enabled"))],
        vec!["Inbound Domain".to_string(), jstr(&d, "domain")],
        vec!["Priority".to_string(), jint(&d, "priority").to_string()],
        vec!["Filters".to_string(), describe_filters(&d)],
        vec!["Catch Type".to_string(), jstr(&d, "catch_type")],
        vec!["Match Type".to_string(), jstr(&d, "match_type")],
        vec![
            "Include Attachments".to_string(),
            jstr(&d, "include_attachments"),
        ],
        vec!["Forwards".to_string(), forwards],
    ];

    output::table(&["FIELD", "VALUE"], &rows);
    Ok(())
}

fn delete(_ctx: &Ctx, client: &Client, inbound_id: &str) -> Result<()> {
    client.delete(&format!("/inbound/{inbound_id}"))?;
    output::success(&format!("Inbound route {inbound_id} deleted successfully."));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ctx, empty_page, Mock};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn stored() -> Value {
        json!({
            "data": {
                "id": "inbound-1",
                "name": "Support",
                "domain": "in.example.com",
                "priority": 50,
                "enabled": true,
                "catch_type": "one",
                "match_type": "one",
                "include_attachments": false,
                "filters": [
                    {"type": "catch_recipient", "key": null, "comparer": "equal", "value": "support"},
                    {"type": "catch_recipient", "key": null, "comparer": "starts-with", "value": "help"},
                    {"type": "match_header", "key": "X-Tag", "comparer": "contains", "value": "vip"}
                ],
                "forwards": [{"type": "webhook", "value": "https://old.example.com", "secret": "s"}]
            }
        })
    }

    #[test]
    fn parse_forwards_splits_type_value() {
        let out = parse_forwards(&s(&[
            "webhook:https://example.com/hook",
            "https://plain.example.com",
            "email:user@example.com",
        ]));
        assert_eq!(
            out[0],
            json!({"type": "webhook", "value": "https://example.com/hook"})
        );
        assert_eq!(
            out[1],
            json!({"type": "webhook", "value": "https://plain.example.com"})
        );
        assert_eq!(
            out[2],
            json!({"type": "email", "value": "user@example.com"})
        );
    }

    #[test]
    fn parse_filters_checks_comparers_keys_and_count() {
        assert_eq!(
            parse_filters(&s(&["equal:support"]), "catch-filter", false).unwrap(),
            vec![json!({"comparer": "equal", "value": "support"})]
        );
        assert_eq!(
            parse_filters(&s(&["X-Tag:contains:a:b"]), "match-filter", true).unwrap(),
            vec![json!({"comparer": "contains", "value": "a:b", "key": "X-Tag"})]
        );
        assert!(parse_filters(&s(&["like:x"]), "catch-filter", false).is_err());
        assert!(parse_filters(&s(&["novalue"]), "catch-filter", false).is_err());
        let six = s(&["equal:a"; 6]);
        assert!(parse_filters(&six, "catch-filter", false).is_err());
    }

    #[test]
    fn create_body_with_filters_and_types() {
        let body = create_body(
            "dom-1",
            Route {
                name: Some("Support".into()),
                inbound_domain: Some("in.example.com".into()),
                catch_filter_type: Some("catch_recipient".into()),
                catch_filter: s(&["equal:support", "starts-with:help"]),
                catch_type: Some("one".into()),
                match_filter_type: Some("match_sender".into()),
                match_filter: s(&["ends-with:@customer.com"]),
                include_attachments: Some(false),
                forwards: s(&["webhook:https://example.com/hook"]),
                ..Route::default()
            },
        )
        .unwrap();
        assert_eq!(
            body,
            json!({
                "domain_id": "dom-1",
                "name": "Support",
                "domain_enabled": true,
                "inbound_domain": "in.example.com",
                "inbound_priority": 100,
                "catch_filter": {"type": "catch_recipient", "filters": [
                    {"comparer": "equal", "value": "support"},
                    {"comparer": "starts-with", "value": "help"}
                ]},
                "catch_type": "one",
                "match_filter": {"type": "match_sender", "filters": [
                    {"comparer": "ends-with", "value": "@customer.com"}
                ]},
                "include_attachments": false,
                "forwards": [{"type": "webhook", "value": "https://example.com/hook"}]
            })
        );
    }

    #[test]
    fn create_body_without_inbound_domain_has_no_priority() {
        let body = create_body(
            "dom-1",
            Route {
                name: Some("Plain".into()),
                domain_enabled: Some(false),
                match_filter_type: Some("match_all".into()),
                forwards: s(&["email:a@b.com"]),
                ..Route::default()
            },
        )
        .unwrap();
        assert_eq!(body["domain_enabled"], false);
        assert!(body.get("inbound_priority").is_none());
        assert!(body.get("catch_filter").is_none());
        assert_eq!(body["match_filter"], json!({"type": "match_all"}));
    }

    #[test]
    fn update_keeps_stored_filters_and_types() {
        let body = update_body(
            &stored(),
            Route {
                name: Some("Renamed".into()),
                ..Route::default()
            },
        )
        .unwrap();
        assert_eq!(
            body,
            json!({
                "name": "Renamed",
                "domain_enabled": true,
                "inbound_domain": "in.example.com",
                "inbound_priority": 50,
                "catch_filter": {"type": "catch_recipient", "filters": [
                    {"comparer": "equal", "value": "support"},
                    {"comparer": "starts-with", "value": "help"}
                ]},
                "catch_type": "one",
                "match_filter": {"type": "match_header", "filters": [
                    {"comparer": "contains", "value": "vip", "key": "X-Tag"}
                ]},
                "match_type": "one",
                "forwards": [{"type": "webhook", "value": "https://old.example.com"}]
            })
        );
    }

    #[test]
    fn update_new_match_type_drops_stored_filters() {
        let body = update_body(
            &stored(),
            Route {
                match_filter_type: Some("match_all".into()),
                include_attachments: Some(true),
                ..Route::default()
            },
        )
        .unwrap();
        assert_eq!(body["match_filter"], json!({"type": "match_all"}));
        assert_eq!(body["include_attachments"], true);
        assert_eq!(body["catch_filter"]["filters"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn update_of_route_without_filters_defaults_match_all() {
        let current =
            json!({"data": {"name": "Old", "enabled": false, "filters": [], "forwards": []}});
        let body = update_body(&current, Route::default()).unwrap();
        assert_eq!(body["match_filter"], json!({"type": "match_all"}));
        assert!(body.get("catch_filter").is_none());
        assert!(body.get("inbound_priority").is_none());
        assert!(body.get("catch_type").is_none());
    }

    #[test]
    fn list_get_delete_hit_their_endpoints() {
        let mock = Mock::fixed(empty_page());
        list(&ctx(true), &mock.client, 0, "dom-1").unwrap();
        get(&ctx(true), &mock.client, "inbound-1").unwrap();
        delete(&ctx(true), &mock.client, "inbound-1").unwrap();

        let reqs = mock.finish();
        assert_eq!(reqs[0].path(), "/inbound");
        assert_eq!(reqs[0].query_values("domain_id"), vec!["dom-1"]);
        assert_eq!(
            (reqs[1].method.as_str(), reqs[1].path()),
            ("GET", "/inbound/inbound-1")
        );
        assert_eq!(
            (reqs[2].method.as_str(), reqs[2].path()),
            ("DELETE", "/inbound/inbound-1")
        );
    }
}
