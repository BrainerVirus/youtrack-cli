//! The YouTrack REST client: authentication, retries and errors over ureq.

use std::io::{ErrorKind, Write};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, http};

use crate::fault::{Fault, Result, quoted};
use crate::output::rfc3339;

pub struct Client {
    agent: Agent,
    base: String,
    token: String,
    pub timeout: Duration,
    debug: bool,
    /// " from <host> (chosen <why>)" when more than one host is logged in, else "".
    from: String,
}

struct Response {
    status: u16,
    reason: String,
    retry_after: String,
    body: Vec<u8>,
}

#[derive(Deserialize, Default)]
struct ErrorBody {
    error: Option<String>,
    error_description: Option<String>,
}

impl Client {
    pub fn new(
        base: &str,
        token: String,
        agent: &str,
        timeout: Duration,
        debug: bool,
        from: String,
    ) -> Client {
        // Fails only when it is already installed.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(timeout))
            .user_agent(agent)
            .accept("application/json")
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent();
        Client {
            agent,
            base: base.into(),
            token,
            timeout,
            debug,
            from,
        }
    }

    fn attempt(
        &self,
        method: &str,
        url: &str,
        body: Option<&str>,
    ) -> std::result::Result<Response, ureq::Error> {
        let mut req = http::Request::builder()
            .method(method)
            .uri(url)
            .header("Authorization", format!("Bearer {}", self.token));
        if body.is_some() {
            req = req.header("Content-Type", "application/json");
        }
        let mut resp = match body {
            Some(text) => self.agent.run(req.body(text)?)?,
            None => self.agent.run(req.body(())?)?,
        };
        if self.debug {
            let mut text = format!("< HTTP/1.1 {}\n", resp.status());
            for (name, value) in resp.headers() {
                let hide = name == "set-cookie";
                text += &format!(
                    "< {name}: {}\n",
                    if hide {
                        "[REDACTED]"
                    } else {
                        value.to_str().unwrap_or("")
                    }
                );
            }
            self.trace(&(text + "\n"));
        }
        Ok(Response {
            status: resp.status().as_u16(),
            reason: resp.status().canonical_reason().unwrap_or_default().into(),
            retry_after: resp
                .headers()
                .get("Retry-After")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .into(),
            body: resp
                .body_mut()
                .with_config()
                .limit(u64::MAX)
                .read_to_vec()?,
        })
    }

    fn trace(&self, text: &str) {
        let _ = std::io::stderr().write_all(text.replace(&self.token, "[REDACTED]").as_bytes());
    }

    /// A GET is sent up to three times while the connection fails or the server answers 429, 502,
    /// 503 or 504; a write is sent once.
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<Response> {
        let url = format!("{}{path}", self.base);
        let last = if method == "GET" { 3 } else { 1 };
        let mut attempt = 1;
        loop {
            let started = Instant::now();
            if self.debug {
                self.trace(&format!(
                    "* Request at {}\n> {method} {url}\n> Authorization: Bearer [REDACTED]\n",
                    rfc3339(now_ms())
                ));
            }
            // Jitter, not a secret.
            let mut wait = Duration::from_nanos(
                started.elapsed().as_nanos() as u64 * 7919 % 250_000_001 + 250_000_000 * attempt,
            );
            match self.attempt(method, &url, body) {
                Ok(r) => {
                    if !matches!(r.status, 429 | 502 | 503 | 504) || attempt >= last {
                        return Ok(r);
                    }
                    if let Ok(secs) = r.retry_after.parse::<u64>() {
                        if secs > 30 {
                            return Ok(r);
                        }
                        wait = Duration::from_secs(secs);
                    }
                }
                Err(e) => {
                    let transient = matches!(&e, ureq::Error::ConnectionFailed)
                        || matches!(&e, ureq::Error::Io(e) if e.kind() != ErrorKind::TimedOut && e.kind() != ErrorKind::InvalidData);
                    if !transient || attempt >= last {
                        return Err(self.net_fault(&e, method, path));
                    }
                }
            }
            sleep(wait);
            attempt += 1;
        }
    }

    fn net_fault(&self, e: &ureq::Error, method: &str, path: &str) -> Fault {
        let url = format!("{}{path}", self.base);
        if let ureq::Error::Timeout(_) = e {
            let short = url.split('?').next().unwrap_or_default();
            return Fault::Other(format!(
                "{method} {short}: request timed out after {} (YTRACK_TIMEOUT)",
                go_duration(self.timeout)
            ));
        }
        let verb = format!("{}{}", &method[..1], method[1..].to_ascii_lowercase());
        let detail = match e {
            ureq::Error::ConnectionFailed => "dial tcp: connect: connection refused".into(),
            ureq::Error::Io(e) if e.kind() == ErrorKind::ConnectionRefused => {
                "dial tcp: connect: connection refused".into()
            }
            e => e.to_string(),
        };
        Fault::Other(format!("{verb} {}: {detail}", quoted(&url)))
    }

    /// The body of a successful answer; any other status is a Fault.
    pub fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<Vec<u8>> {
        let r = self.send(method, path, body)?;
        if (200..300).contains(&r.status) {
            return Ok(r.body);
        }
        let e: ErrorBody = serde_json::from_slice(&r.body).unwrap_or_default();
        let (code, desc) = (
            e.error.unwrap_or_default(),
            e.error_description.unwrap_or_default(),
        );
        let msg = match (desc.as_str(), code.as_str()) {
            ("", "") => r.reason,
            ("", code) => code.into(),
            (desc, code) if code.is_empty() || code == desc => desc.into(),
            (desc, code) => format!("{desc} ({code})"),
        };
        let head = format!("HTTP {}{}", r.status, self.from);
        Err(Fault::Api {
            status: r.status,
            code,
            msg: if msg.is_empty() {
                head
            } else {
                format!("{head}: {msg}")
            },
        })
    }

    pub fn json<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<T> {
        let bytes = self.call(method, path, body)?;
        serde_json::from_slice(&bytes)
            .map_err(|e| Fault::Other(format!("decoding {path} response: {e}")))
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// A duration as Go prints it: 1m0s, 30s, 1.5s, 200ms.
pub fn go_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        return if ms == 0 {
            "0s".into()
        } else {
            format!("{ms}ms")
        };
    }
    let secs = format!("{}.{:03}", ms / 1000 % 60, ms % 1000);
    let secs = secs.trim_end_matches('0').trim_end_matches('.');
    match (ms / 3_600_000, ms / 60_000 % 60) {
        (0, 0) => format!("{secs}s"),
        (0, m) => format!("{m}m{secs}s"),
        (h, m) => format!("{h}h{m}m{secs}s"),
    }
}

/// Go's url.QueryEscape with spaces as %20.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
