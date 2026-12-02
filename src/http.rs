//! Every HTTP request of the CLI goes through [`agent`]: a timeout, the proxy
//! from the environment, and the bundled certificates plus the system ones.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::{ClientConfig, RootCertStore};

pub const TIMEOUT: Duration = Duration::from_secs(30);

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The agent for requests to `url`.
pub fn agent(url: &str) -> ureq::Agent {
    agent_with(url, &|name| std::env::var(name).ok())
}

fn agent_with(url: &str, env: Env) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout(TIMEOUT)
        .tls_config(tls_config())
        // The proxy is picked here, so that no_proxy is respected.
        .try_proxy_from_env(false);
    if let Some(proxy) = proxy_setting(url, env).and_then(|(name, value)| parse_proxy(name, &value))
    {
        builder = builder.proxy(proxy);
    }
    builder.build()
}

/// The env variable and the value of the proxy for `url`: `https_proxy` or
/// `http_proxy` by the scheme, then `all_proxy`, lower case first. `None`
/// when none is set or `no_proxy` covers the host.
fn proxy_setting(url: &str, env: Env) -> Option<(&'static str, String)> {
    let (scheme, host) = scheme_and_host(url)?;
    let names: [&'static str; 4] = if scheme == "https" {
        ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]
    } else {
        ["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"]
    };
    let (name, value) = names.into_iter().find_map(|name| {
        env(name)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(|v| (name, v))
    })?;

    let no_proxy = env("no_proxy")
        .or_else(|| env("NO_PROXY"))
        .unwrap_or_default();
    if no_proxy_covers(&no_proxy, &host) {
        return None;
    }
    Some((name, value))
}

/// Whether a comma-separated `no_proxy` list covers `host`: `*`, the host
/// itself, or a domain it is in. A leading dot and a port are ignored.
fn no_proxy_covers(list: &str, host: &str) -> bool {
    list.split(',').map(str::trim).any(|entry| {
        if entry == "*" {
            return true;
        }
        let entry = entry.trim_start_matches('.');
        // A port, but not the colons of an IPv6 address.
        let entry = match entry.rsplit_once(':') {
            Some((name, port)) if !name.contains(':') && port.parse::<u16>().is_ok() => name,
            _ => entry,
        };
        let entry = entry.trim_start_matches('[').trim_end_matches(']');
        !entry.is_empty()
            && (host.eq_ignore_ascii_case(entry)
                || host
                    .to_ascii_lowercase()
                    .ends_with(&format!(".{}", entry.to_ascii_lowercase())))
    })
}

/// The scheme and the lower case host of a URL, without credentials, port or
/// IPv6 brackets.
fn scheme_and_host(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host_port.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host_port.split(':').next().unwrap_or_default(),
    };
    (!host.is_empty()).then(|| (scheme.to_ascii_lowercase(), host.to_ascii_lowercase()))
}

/// An http proxy URL as a ureq proxy. Anything else is skipped with a
/// warning that names the variable, never the value: it can hold a password.
fn parse_proxy(name: &str, value: &str) -> Option<ureq::Proxy> {
    let (http, with_scheme) = match value.split_once("://") {
        None => (true, format!("http://{value}")),
        Some((scheme, _)) => (scheme.eq_ignore_ascii_case("http"), value.to_string()),
    };
    // ureq takes "http://" as a proxy on the host "http".
    if http && scheme_and_host(&with_scheme).is_some() {
        if let Ok(proxy) = ureq::Proxy::new(value) {
            return Some(proxy);
        }
    }
    warn_once(&format!(
        "{name} is not an http:// proxy URL, so requests skip the proxy. The CLI supports \
http://[user:password@]host:port proxies only."
    ));
    None
}

/// One warning per run is enough, every request builds an agent.
fn warn_once(msg: &str) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        crate::output::warn(msg);
    }
}

/// The bundled roots plus the system ones. With `SSL_CERT_FILE` or
/// `SSL_CERT_DIR` set, the certificates there instead of the system ones.
fn root_store() -> RootCertStore {
    let mut roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    // A missing or unreadable system store is no reason to fail: a container
    // without a CA bundle still has the bundled roots.
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    roots
}

/// The same TLS setup as ureq's default, with the wider root store. Built
/// once per run, reading the system store takes a moment.
fn tls_config() -> Arc<ClientConfig> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let config = ClientConfig::builder_with_provider(
                rustls::crypto::ring::default_provider().into(),
            )
            .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
            .expect("ring supports TLS 1.2 and 1.3")
            .with_root_certificates(root_store())
            .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Mock;
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::CertificateDer;
    use serde_json::json;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};

    const TEST_CA: &str = "-----BEGIN CERTIFICATE-----
MIIBmTCCAT+gAwIBAgIUaoTfB0z3Sd81hOdnm2WLrKUQpnEwCgYIKoZIzj0EAwIw
ITEfMB0GA1UEAwwWTWFpbGVyU2VuZCBDTEkgdGVzdCBDQTAgFw0yNjEyMDIxMzAw
MjJaGA8yMTI2MTEwODEzMDAyMlowITEfMB0GA1UEAwwWTWFpbGVyU2VuZCBDTEkg
dGVzdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDYYHbUDbph1nsjVcDbZ
nwoIxBjMYqOMW2SqPdKRiAPp9YTqjfkg3kQarlr95agAK8/jeWx3jVwqjGBKXqEV
4GqjUzBRMB0GA1UdDgQWBBSjStLW+r6SLI7NANEt3qlc3RWp1zAfBgNVHSMEGDAW
gBSjStLW+r6SLI7NANEt3qlc3RWp1zAPBgNVHRMBAf8EBTADAQH/MAoGCCqGSM49
BAMCA0gAMEUCIQDJgZdipNfTH6virPTb/zzRHg+zDQkrjR0BoF7/0HEt0gIgQhr1
Iy+gBQVpGt/OZpppKnz818nGUdmdNR/Or+EQQ5I=
-----END CERTIFICATE-----
";

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn setting(url: &str, pairs: &[(&str, &str)]) -> Option<(&'static str, String)> {
        proxy_setting(url, &env(pairs))
    }

    #[test]
    fn proxy_follows_the_scheme_of_the_url() {
        let both = [
            ("https_proxy", "http://secure:3128"),
            ("http_proxy", "http://plain:3128"),
        ];

        assert_eq!(
            setting("https://api.mailersend.com/v1/domains", &both),
            Some(("https_proxy", "http://secure:3128".into()))
        );
        assert_eq!(
            setting("http://localhost:8080/v1", &both),
            Some(("http_proxy", "http://plain:3128".into()))
        );
    }

    #[test]
    fn lower_case_wins_then_upper_case_then_all_proxy() {
        let url = "https://api.mailersend.com/v1";

        assert_eq!(
            setting(
                url,
                &[
                    ("HTTPS_PROXY", "http://upper:1"),
                    ("https_proxy", "http://lower:1")
                ]
            ),
            Some(("https_proxy", "http://lower:1".into()))
        );
        assert_eq!(
            setting(
                url,
                &[
                    ("HTTPS_PROXY", "http://upper:1"),
                    ("ALL_PROXY", "http://all:1")
                ]
            ),
            Some(("HTTPS_PROXY", "http://upper:1".into()))
        );
        assert_eq!(
            setting(
                url,
                &[
                    ("ALL_PROXY", "http://all:1"),
                    ("http_proxy", "http://plain:1")
                ]
            ),
            Some(("ALL_PROXY", "http://all:1".into()))
        );
        assert_eq!(setting(url, &[("https_proxy", "  ")]), None);
        assert_eq!(setting(url, &[]), None);
    }

    #[test]
    fn no_proxy_covers_hosts_domains_and_everything() {
        let proxy = ("https_proxy", "http://proxy:3128");
        let covered = |url: &str, list: &str| setting(url, &[proxy, ("no_proxy", list)]).is_none();

        assert!(covered("https://api.mailersend.com/v1", "mailersend.com"));
        assert!(covered("https://mailersend.com/", ".mailersend.com"));
        assert!(covered(
            "https://API.MailerSend.com/v1",
            "other.test, .mailersend.com"
        ));
        assert!(covered("http://localhost:8080/v1", "localhost:8080"));
        assert!(covered("http://127.0.0.1:9000/v1", "127.0.0.1"));
        assert!(covered(
            "https://user:pw@api.mailersend.com/v1",
            "api.mailersend.com"
        ));
        assert!(covered("https://api.mailersend.com/v1", "*"));
        assert!(!covered("https://notmailersend.com/", "mailersend.com"));
        assert!(!covered(
            "https://api.mailersend.com/v1",
            "app.mailersend.com"
        ));
        assert!(!covered("https://api.mailersend.com/v1", ""));

        assert_eq!(
            setting(
                "https://api.mailersend.com/v1",
                &[proxy, ("NO_PROXY", "mailersend.com")]
            ),
            None,
            "upper case NO_PROXY works too"
        );
    }

    #[test]
    fn only_http_proxies_are_used() {
        assert!(parse_proxy("https_proxy", "http://proxy.corp:3128").is_some());
        assert!(parse_proxy("https_proxy", "http://user:pass@proxy.corp:3128").is_some());
        assert!(parse_proxy("https_proxy", "proxy.corp:3128").is_some());
        assert!(parse_proxy("https_proxy", "https://proxy.corp:3128").is_none());
        assert!(parse_proxy("all_proxy", "socks5://proxy.corp:1080").is_none());
        assert!(parse_proxy("https_proxy", "http://").is_none());
    }

    /// A proxy that records the first request it gets and refuses it.
    fn fake_proxy() -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut out = stream.try_clone().unwrap();
            let mut head = Vec::new();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                if line.is_empty() {
                    break;
                }
                head.push(line);
            }
            let _ = out.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
            head
        });
        (port, handle)
    }

    #[test]
    fn https_requests_tunnel_through_the_proxy_with_its_credentials() {
        let (port, proxy) = fake_proxy();
        let vars = env(&[("https_proxy", &format!("http://user:pass@127.0.0.1:{port}"))]);
        let url = "https://api.mailersend.test/v1/domains";

        let res = agent_with(url, &vars).get(url).call();

        assert!(res.is_err(), "the fake proxy refuses the tunnel");
        let head = proxy.join().unwrap();
        assert_eq!(head[0], "CONNECT api.mailersend.test:443 HTTP/1.1");
        // "user:pass" in base64.
        assert!(
            head.iter()
                .any(|l| l == "Proxy-Authorization: basic dXNlcjpwYXNz"),
            "{head:?}"
        );
    }

    #[test]
    fn hosts_in_no_proxy_are_reached_directly() {
        let mock = Mock::fixed(json!({"data": []}));
        let url = format!("{}/domains", mock.base);
        // Nothing listens on port 9, so a request through this proxy fails.
        let dead_proxy = ("http_proxy", "http://127.0.0.1:9");

        let through_proxy = agent_with(&url, &env(&[dead_proxy])).get(&url).call();
        let direct = agent_with(&url, &env(&[dead_proxy, ("no_proxy", "127.0.0.1")]))
            .get(&url)
            .call();

        assert!(through_proxy.is_err());
        assert_eq!(direct.unwrap().status(), 200);
        assert_eq!(mock.finish().len(), 1);
    }

    fn ca_subject() -> Vec<u8> {
        let der = CertificateDer::from_pem_slice(TEST_CA.as_bytes()).unwrap();
        let mut store = RootCertStore::empty();
        store.add_parsable_certificates([der]);
        store.roots[0].subject.as_ref().to_vec()
    }

    /// The root store with `SSL_CERT_FILE` pointing at a file with `pem`.
    fn root_store_with_cert_file(name: &str, pem: &str) -> RootCertStore {
        let file =
            std::env::temp_dir().join(format!("ms-cli-certs-{}-{name}.pem", std::process::id()));
        std::fs::write(&file, pem).unwrap();
        let _guard = crate::api::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let old = (
            std::env::var_os("SSL_CERT_FILE"),
            std::env::var_os("SSL_CERT_DIR"),
        );
        std::env::set_var("SSL_CERT_FILE", &file);
        std::env::remove_var("SSL_CERT_DIR");
        let store = root_store();
        match old.0 {
            Some(v) => std::env::set_var("SSL_CERT_FILE", v),
            None => std::env::remove_var("SSL_CERT_FILE"),
        }
        if let Some(v) = old.1 {
            std::env::set_var("SSL_CERT_DIR", v);
        }
        let _ = std::fs::remove_file(&file);
        store
    }

    #[test]
    fn root_store_has_the_bundled_roots_and_the_system_ones() {
        let store = root_store_with_cert_file("ca", TEST_CA);

        assert_eq!(store.roots.len(), webpki_roots::TLS_SERVER_ROOTS.len() + 1);
        let subject = ca_subject();
        assert!(store.roots.iter().any(|r| r.subject.as_ref() == subject));
    }

    #[test]
    fn root_store_keeps_the_bundled_roots_when_the_system_has_none() {
        let store = root_store_with_cert_file("empty", "");

        assert_eq!(store.roots.len(), webpki_roots::TLS_SERVER_ROOTS.len());
    }

    /// A request built anywhere else would skip the proxy and the system
    /// certificates.
    #[test]
    fn every_request_goes_through_this_module() {
        fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    rust_files(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&src, &mut files);

        let builders = [
            "ureq::AgentBuilder",
            "ureq::agent(",
            "ureq::get(",
            "ureq::post(",
        ];
        let offenders: Vec<String> = files
            .iter()
            .filter(|f| !f.ends_with("http.rs"))
            .filter_map(|f| {
                let text = std::fs::read_to_string(f).unwrap();
                builders
                    .iter()
                    .any(|b| text.contains(b))
                    .then(|| f.strip_prefix(&src).unwrap().display().to_string())
            })
            .collect();
        assert!(offenders.is_empty(), "use http::agent() in {offenders:?}");
    }

    #[test]
    fn tls_config_is_built_once() {
        assert!(Arc::ptr_eq(&tls_config(), &tls_config()));
    }
}
