//! GETs to GitHub: https on every hop, and the token only for the API's own host.

use std::io::Read;
use std::time::{Duration, Instant};

use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, Body, http};

use crate::fault::quoted;

/// As Go's client: the tenth redirect is not followed.
const MAX_REQUESTS: usize = 10;

pub struct Web {
    agent: Agent,
    /// The least of a request's own limit and what is left until the deadline.
    limit: Duration,
    deadline: Option<Instant>,
}

pub enum WebError {
    /// A redirect left https; it was not followed.
    OffHttps,
    /// The connection failed, in Go's words where ytrack knows them.
    Failed(String),
}

pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub accept: &'a str,
    pub token: &'a str,
    pub follow: bool,
}

impl<'a> Request<'a> {
    pub fn get(url: &'a str) -> Request<'a> {
        Request {
            method: "GET",
            url,
            accept: "",
            token: "",
            follow: true,
        }
    }
}

pub struct Answer {
    pub status: u16,
    resp: http::Response<Body>,
}

impl Answer {
    pub fn header(&self, name: &str) -> &str {
        let value = self.resp.headers().get(name);
        value.and_then(|v| v.to_str().ok()).unwrap_or_default()
    }

    /// Reads at most `limit` bytes of the body.
    pub fn read(&mut self, limit: u64) -> Result<Vec<u8>, String> {
        let mut data = vec![];
        let body = self.resp.body_mut().with_config().limit(u64::MAX).reader();
        match body.take(limit).read_to_end(&mut data) {
            Ok(_) => Ok(data),
            Err(e) => Err(detail(&ureq::Error::from(e))),
        }
    }
}

/// The host of a URL with its port, in lower case.
pub fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or("", |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    authority.to_ascii_lowercase()
}

pub fn is_https(url: &str) -> bool {
    url.get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
}

/// The URL that a Location header on `base` means.
pub fn join(base: &str, location: &str) -> String {
    let location = location.split('#').next().unwrap_or_default();
    let scheme_end = location.find(':').unwrap_or(0);
    let absolute = scheme_end > 0
        && location[..scheme_end]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if absolute {
        return location.into();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    if location.starts_with("//") {
        return format!("{scheme}:{location}");
    }
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let dir = match location.as_bytes().first() {
        Some(b'/') => "",
        None | Some(b'?') => path,
        _ => &path[..path.rfind('/').map_or(0, |i| i + 1)],
    };
    let slash = if dir.is_empty() && !location.starts_with('/') {
        "/"
    } else {
        ""
    };
    format!("{scheme}://{authority}{dir}{slash}{location}")
}

fn detail(e: &ureq::Error) -> String {
    use std::io::ErrorKind;
    match e {
        ureq::Error::ConnectionFailed => "dial tcp: connect: connection refused".into(),
        ureq::Error::Io(e) if e.kind() == ErrorKind::ConnectionRefused => {
            "dial tcp: connect: connection refused".into()
        }
        ureq::Error::Io(e) if e.kind() == ErrorKind::UnexpectedEof => "unexpected EOF".into(),
        ureq::Error::Timeout(_) => "context deadline exceeded".into(),
        ureq::Error::HostNotFound => "dial tcp: lookup: no such host".into(),
        e => e.to_string(),
    }
}

impl Web {
    /// `limit` bounds each request with its body, `total` everything this client does.
    pub fn new(version: &str, limit: Duration, total: Option<Duration>) -> Web {
        // Fails only when it is already installed.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            // Followed by hand: each hop is checked before it is requested.
            .max_redirects(0)
            .user_agent(format!("ytrack/{version}"))
            .accept("")
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent();
        Web {
            agent,
            limit,
            deadline: total.map(|t| Instant::now() + t),
        }
    }

    pub fn send(&self, r: &Request) -> Result<Answer, WebError> {
        let started = Instant::now();
        let mut end = started + self.limit;
        if let Some(d) = self.deadline {
            end = end.min(d);
        }
        let mut url = r.url.to_string();
        let mut token = r.token;
        for _ in 0..MAX_REQUESTS {
            if !is_https(&url) {
                return Err(WebError::OffHttps);
            }
            let left = end.saturating_duration_since(Instant::now());
            let resp = self.hop(r, &url, token, left).map_err(|e| {
                let verb = format!("{}{}", &r.method[..1], r.method[1..].to_ascii_lowercase());
                WebError::Failed(format!("{verb} {}: {}", quoted(&url), detail(&e)))
            })?;
            let answer = Answer {
                status: resp.status().as_u16(),
                resp,
            };
            let location = answer.header("Location");
            let redirect = matches!(answer.status, 301 | 302 | 303 | 307 | 308);
            if !r.follow || !redirect || location.is_empty() {
                return Ok(answer);
            }
            url = join(&url, location);
            // GitHub sends asset downloads to its object storage, which must not see the token.
            if host(&url) != host(r.url) {
                token = "";
            }
        }
        Err(WebError::Failed(format!(
            "Get {}: stopped after 10 redirects",
            quoted(&url)
        )))
    }

    fn hop(
        &self,
        r: &Request,
        url: &str,
        token: &str,
        left: Duration,
    ) -> Result<http::Response<Body>, ureq::Error> {
        let mut req = http::Request::builder().method(r.method).uri(url);
        if !r.accept.is_empty() {
            req = req.header("Accept", r.accept);
        }
        if r.accept == super::release::GITHUB_JSON {
            req = req.header("X-GitHub-Api-Version", "2022-11-28");
        }
        if !token.is_empty() {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        let req = self
            .agent
            .configure_request(req.body(())?)
            .timeout_global(Some(left.max(Duration::from_millis(1))))
            .build();
        self.agent.run(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_location_it_resolves_it_against_the_request() {
        let base = "https://a.example:8443/x/y?q=1";
        for (location, want) in [
            ("https://b.example/z#frag", "https://b.example/z"),
            ("http://b.example/z", "http://b.example/z"),
            ("//b.example/z", "https://b.example/z"),
            ("/z?a=b:c", "https://a.example:8443/z?a=b:c"),
            ("z", "https://a.example:8443/x/z"),
            ("?p=2", "https://a.example:8443/x/y?p=2"),
        ] {
            assert_eq!(join(base, location), want);
        }
        assert_eq!(join("https://a.example", "z"), "https://a.example/z");
    }

    #[test]
    fn given_a_url_off_https_it_sends_nothing() {
        let web = Web::new("1.0.0", Duration::from_secs(5), None);
        for url in ["http://127.0.0.1:9/x", "httpsx://127.0.0.1/", "ftp://a"] {
            assert!(matches!(
                web.send(&Request::get(url)),
                Err(WebError::OffHttps)
            ));
        }
    }

    #[test]
    fn given_hosts_it_compares_them_with_their_port_and_without_case() {
        assert_eq!(host("https://API.github.com/x"), "api.github.com");
        assert_ne!(
            host("https://api.github.com:444/"),
            host("https://api.github.com/")
        );
        // Credentials in a URL make it another host, so the token stays home.
        assert_ne!(
            host("https://api.github.com@evil.example/"),
            "api.github.com"
        );
    }
}
