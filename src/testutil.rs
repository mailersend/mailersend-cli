//! Shared HTTP mock for command tests.

use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

use serde_json::Value;

use crate::api::{Client, ENV_LOCK};

/// One request the mock received.
#[derive(Debug, Clone)]
pub struct Captured {
    pub method: String,
    pub url: String,
    pub body: String,
}

impl Captured {
    pub fn path(&self) -> &str {
        self.url.split('?').next().unwrap_or_default()
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("request body is JSON")
    }

    /// Decoded query pairs, in order.
    pub fn query(&self) -> Vec<(String, String)> {
        let Some((_, qs)) = self.url.split_once('?') else {
            return Vec::new();
        };
        qs.split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (decode(k), decode(v))
            })
            .collect()
    }

    pub fn query_values(&self, key: &str) -> Vec<String> {
        self.query()
            .into_iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v)
            .collect()
    }
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A local HTTP server that answers every request with the JSON the
/// `respond` closure returns for its path, and records each request.
pub struct Mock {
    server: Arc<tiny_http::Server>,
    rx: mpsc::Receiver<Captured>,
    handle: JoinHandle<()>,
    pub client: Client,
}

impl Mock {
    pub fn start<F>(respond: F) -> Self
    where
        F: Fn(&str) -> Value + Send + 'static,
    {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind mock"));
        let base = format!("http://{}", server.server_addr().to_ip().expect("ip addr"));
        let (tx, rx) = mpsc::channel();
        let srv = server.clone();
        let handle = std::thread::spawn(move || {
            for mut req in srv.incoming_requests() {
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let cap = Captured {
                    method: req.method().to_string(),
                    url: req.url().to_string(),
                    body,
                };
                let resp_body = respond(cap.path());
                let _ = tx.send(cap);
                let resp = tiny_http::Response::from_string(resp_body.to_string()).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .expect("header"),
                );
                let _ = req.respond(resp);
            }
        });
        let client = {
            let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            std::env::set_var("MAILERSEND_API_BASE_URL", &base);
            let client = Client::new("test-token".into(), false);
            std::env::remove_var("MAILERSEND_API_BASE_URL");
            client
        };
        Mock {
            server,
            rx,
            handle,
            client,
        }
    }

    /// Answers every request with the same body.
    pub fn fixed(body: Value) -> Self {
        Self::start(move |_| body.clone())
    }

    /// Stops the server and returns every request it served.
    pub fn finish(self) -> Vec<Captured> {
        self.server.unblock();
        let _ = self.handle.join();
        self.rx.try_iter().collect()
    }
}

/// An empty single-page list response.
pub fn empty_page() -> Value {
    serde_json::json!({ "data": [], "links": { "next": null }, "meta": {} })
}

pub fn ctx(json: bool) -> crate::cli::Ctx {
    crate::cli::Ctx {
        profile: None,
        verbose: false,
        json,
    }
}
