//! The YouTrack REST client: authentication, retries, redirects, proxies and errors over ureq,
//! with the rules of Go's net/http.

use std::fmt::{self, Debug};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::verify_server_name;
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, StreamOwned,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use ureq::config::Config;
use ureq::tls::{RootCerts, TlsConfig};
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, RustlsConnector, Transport,
    TransportAdapter,
};
use ureq::{Agent, http};

use crate::config::env;
use crate::fault::{Fault, Result, quoted};
use crate::jq::{Escape, Json, Reader, prettify};
use crate::output::rfc3339;

/// Request headers in the order given, with canonical names.
pub type Headers = Vec<(String, String)>;

pub struct Client {
    agent: Agent,
    wire: Arc<Mutex<Wire>>,
    base: String,
    token: String,
    user_agent: String,
    pub timeout: Duration,
    debug: bool,
    /// " from <host> (chosen <why>)" when more than one host is logged in, else "".
    from: String,
}

/// A response whose headers arrived. Reading its body may have failed.
pub struct Response {
    /// The protocol of the status line, such as HTTP/1.1.
    pub proto: String,
    pub code: u16,
    /// The code and reason as the server sent them, such as "200 OK".
    pub status: String,
    /// Sorted by name; a repeated header has its values joined with ", ".
    pub headers: Headers,
    /// What arrived of the body.
    pub received: Vec<u8>,
    /// How reading the rest failed.
    cut: Option<ureq::Error>,
}

#[derive(Deserialize, Default)]
struct ErrorBody {
    error: Option<String>,
    error_description: Option<String>,
}

/// A body too large to hold in memory. It is opened again for each redirect that resends it.
pub struct Upload<'a> {
    pub content_type: String,
    /// Exactly what the reader gives; a reader that cannot must fail instead of ending early.
    pub length: u64,
    pub open: &'a dyn Fn() -> std::io::Result<Box<dyn Read>>,
}

#[derive(Clone, Copy)]
enum Payload<'a> {
    Bytes(&'a [u8]),
    Upload(&'a Upload<'a>),
}

/// Where the body of a successful answer goes instead of memory.
struct Sink<'a> {
    to: &'a mut dyn Write,
    written: u64,
}

/// A request that got no response, as Go words it.
struct NetError {
    msg: String,
    timeout: bool,
    transient: bool,
}

/// What ureq hides from its callers: the request target to send and the status line received.
#[derive(Default)]
struct Wire {
    target: Option<Target>,
    status_line: String,
}

struct Target {
    /// Path and query exactly as given; http::Uri refuses some that servers accept.
    path: String,
    origin: String,
}

impl Response {
    pub fn header(&self, name: &str) -> &str {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map_or("", |(_, v)| v)
    }

    /// The whole body, or how reading it failed.
    pub fn body(&self) -> std::result::Result<&[u8], String> {
        match &self.cut {
            None => Ok(&self.received),
            Some(ureq::Error::Timeout(_)) => Err("context deadline exceeded (Client.Timeout or context cancellation while reading body)".into()),
            Some(ureq::Error::Io(e)) if e.kind() == ErrorKind::UnexpectedEof => {
                Err("unexpected EOF".into())
            }
            Some(ureq::Error::Io(e)) => Err(e.to_string()),
            Some(e) => Err(e.to_string()),
        }
    }

    fn ok(&self) -> bool {
        (200..300).contains(&self.code)
    }
}

/// Go's canonical form of a header name: Content-Type, X-Request-Id. A name that is not valid stays
/// as it is.
pub fn canonical(name: &str) -> String {
    if !name.chars().all(token_char) {
        return name.into();
    }
    let mut upper = true;
    name.chars()
        .map(|c| {
            let c = if upper {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            };
            upper = c == '-';
            c
        })
        .collect()
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

/// The parts of an absolute URL that decide where a request goes.
pub struct Url {
    pub scheme: String,
    pub host: String,
    /// The path as written, still escaped.
    pub path: String,
    pub query: Option<String>,
    /// The user info of the URL, "" without any. Never print it whole.
    user: String,
}

impl Url {
    pub fn parse(s: &str) -> std::result::Result<Url, String> {
        let s = s.split('#').next().unwrap_or_default();
        let fail = |why: String| Err(format!("parse {}: {why}", quoted(s)));
        if s.chars().any(|c| c.is_ascii_control()) {
            return fail("net/url: invalid control character in URL".into());
        }
        let Some((scheme, rest)) = s.split_once("://") else {
            return fail("missing protocol scheme".into());
        };
        let at = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, rest) = rest.split_at(at);
        let (path, query) = match rest.split_once('?') {
            Some((p, q)) => (p, Some(q.to_string())),
            None => (rest, None),
        };
        let bytes = path.as_bytes();
        for (i, b) in bytes.iter().enumerate() {
            let hex = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_hexdigit);
            if *b == b'%' && !(hex(i + 1) && hex(i + 2)) {
                let end = path.len().min(i + 3);
                let bad = String::from_utf8_lossy(&bytes[i..end]);
                return fail(format!("invalid URL escape {}", quoted(&bad)));
            }
        }
        Ok(Url {
            scheme: scheme.to_ascii_lowercase(),
            host: authority
                .rsplit_once('@')
                .map_or(authority, |(_, h)| h)
                .into(),
            path: escape_path(path),
            query,
            user: authority.rsplit_once('@').map_or("", |(u, _)| u).into(),
        })
    }

    /// A Location header, or another reference of the server, against this URL. Errors quote it as
    /// it was given.
    fn join(&self, location: &str) -> std::result::Result<Url, String> {
        self.resolve(location).map_err(|e| {
            let why = e.rsplit_once("\": ").map_or(e.as_str(), |(_, why)| why);
            format!("parse {}: {why}", quoted(location))
        })
    }

    fn resolve(&self, location: &str) -> std::result::Result<Url, String> {
        let scheme = location.split([':', '/', '?', '#']).next().unwrap_or("");
        if location[scheme.len()..].starts_with("://") && !scheme.is_empty() {
            return Url::parse(location);
        }
        let origin = format!("{}://{}", self.scheme, self.host);
        if location.starts_with("//") {
            return Url::parse(&format!("{}:{location}", self.scheme));
        }
        if location.starts_with('/') {
            let mut u = Url::parse(&format!("{origin}{location}"))?;
            u.path = clean_dots(&u.path);
            return Ok(u);
        }
        if location.starts_with('?') {
            return Url::parse(&format!("{origin}{}{location}", self.path));
        }
        let folder = &self.path[..self.path.rfind('/').map_or(0, |i| i + 1)];
        let folder = if folder.is_empty() { "/" } else { folder };
        let mut u = Url::parse(&format!("{origin}{folder}{location}"))?;
        u.path = clean_dots(&u.path);
        Ok(u)
    }

    /// The URL without its query and with any password hidden, as Go shows it.
    fn redacted(&self) -> String {
        let user = match self.user.split_once(':') {
            Some((name, _)) => format!("{name}:xxxxx@"),
            None if self.user.is_empty() => String::new(),
            None => format!("{}@", self.user),
        };
        format!("{}://{user}{}{}", self.scheme, self.host, self.path)
    }

    fn target(&self) -> String {
        let path = if self.path.is_empty() {
            "/"
        } else {
            &self.path
        };
        match &self.query {
            Some(q) => format!("{path}?{q}"),
            None => path.into(),
        }
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}://{}{}", self.scheme, self.host, self.path)?;
        match &self.query {
            Some(q) => write!(f, "?{q}"),
            None => Ok(()),
        }
    }
}

/// Escapes a path as Go sends it: unchanged when every byte is allowed, else wholly re-escaped.
fn escape_path(path: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~$&+,/:;=@".contains(&b);
    if path.bytes().all(|b| plain(b) || b"!'()*[]%".contains(&b)) {
        return path.into();
    }
    let raw = path.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            // Checked by Url::parse: two hex digits follow.
            let b = u8::from_str_radix(&path[i + 1..i + 3], 16).unwrap_or_default();
            push_escaped(&mut out, b, plain(b));
            i += 3;
        } else {
            push_escaped(&mut out, raw[i], plain(raw[i]));
            i += 1;
        }
    }
    out
}

fn push_escaped(out: &mut String, b: u8, plain: bool) {
    if plain {
        out.push(b as char);
    } else {
        out.push_str(&format!("%{b:02X}"));
    }
}

/// Resolves "." and ".." segments.
fn clean_dots(path: &str) -> String {
    let mut out: Vec<&str> = vec![];
    let mut segments = path.split('/').skip(1).peekable();
    while let Some(s) = segments.next() {
        let last = segments.peek().is_none();
        match s {
            "." | ".." => {
                if s == ".." {
                    out.pop();
                }
                if last {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    format!("/{}", out.join("/"))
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
        let config = Agent::config_builder()
            .http_status_as_error(false)
            .allow_non_standard_methods(true)
            .timeout_global(Some(timeout))
            // Redirects and proxies follow Go's rules here, not ureq's.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .proxy(None)
            .user_agent(agent)
            .tls_config(
                TlsConfig::builder()
                    .root_certs(root_certs())
                    .unversioned_rustls_crypto_provider(tls_provider())
                    .build(),
            )
            .build();
        let wire = Arc::new(Mutex::new(Wire::default()));
        let connector = Dial.chain(Tls::default()).chain(Tap(wire.clone()));
        Client {
            agent: Agent::with_parts(config, connector, NoResolver),
            wire,
            base: base.into(),
            token,
            user_agent: agent.into(),
            timeout,
            debug,
            from,
        }
    }

    /// Whether `u` is under the service URL, the only place the token is sent to.
    fn in_scope(&self, u: &Url) -> bool {
        let Ok(base) = Url::parse(&self.base) else {
            return false;
        };
        let prefix = base.path.trim_end_matches('/');
        u.scheme == base.scheme
            && u.host.eq_ignore_ascii_case(&base.host)
            && (prefix.is_empty() || u.path == prefix || u.path.starts_with(&format!("{prefix}/")))
    }

    /// One request and one response, without redirects.
    fn round_trip(
        &self,
        method: &str,
        url: &Url,
        headers: &Headers,
        body: Option<Payload>,
        sink: Option<&mut Sink>,
    ) -> std::result::Result<Response, NetError> {
        let authorized = !self.token.is_empty() && self.in_scope(url);
        let mut sent = headers.clone();
        sent.retain(|(n, _)| n != "Authorization");
        if self.debug {
            let mut shown = sent.clone();
            if authorized {
                shown.push(("Authorization".into(), format!("Bearer {REDACTED}")));
            }
            self.trace(&format!(
                "* Request at {}\n> {method} {url}\n{}",
                rfc3339(now_ms()),
                header_lines("> ", &join_headers(shown))
            ));
        }
        let started = Instant::now();
        let result = self.exchange(method, url, sent, authorized, body, sink);
        if self.debug {
            let took = go_duration(started.elapsed());
            match &result {
                Ok(r) => self.trace(&format!(
                    "< {} {} ({took})\n{}\n",
                    r.proto,
                    r.status,
                    header_lines("< ", &r.headers)
                )),
                Err(e) => self.trace(&format!("* Request failed after {took}: {}\n", e.msg)),
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn exchange(
        &self,
        method: &str,
        url: &Url,
        sent: Headers,
        authorized: bool,
        body: Option<Payload>,
        sink: Option<&mut Sink>,
    ) -> std::result::Result<Response, NetError> {
        let given = |name: &str| sent.iter().any(|(n, v)| n == name && !v.is_empty());
        // As Go does: ask for gzip and undo it, unless the caller chose an encoding.
        let gzip = !given("Accept-Encoding") && !given("Range") && method != "HEAD";
        let mut req = http::Request::builder().method(method);
        if gzip {
            req = req.header("Accept-Encoding", "gzip");
        }
        if !given("Accept") {
            req = req.header("Accept", "application/json");
        }
        if authorized {
            req = req.header("Authorization", format!("Bearer {}", self.token));
        }
        req = req.header("User-Agent", &self.user_agent);
        // Go sets these itself, whatever the caller gave.
        const OWN: [&str; 5] = [
            "Host",
            "User-Agent",
            "Content-Length",
            "Transfer-Encoding",
            "Trailer",
        ];
        for (name, value) in &sent {
            if !OWN.contains(&name.as_str()) && !(name == "Accept" && value.is_empty()) {
                req = req.header(name, value);
            }
        }
        let body = body.filter(|b| !matches!(b, Payload::Bytes([])));
        let bodyless = body.is_none();
        if bodyless && matches!(method, "POST" | "PUT" | "PATCH") {
            req = req.header("Content-Length", "0");
        }
        {
            let mut wire = self.wire.lock().unwrap_or_else(PoisonError::into_inner);
            wire.status_line.clear();
            wire.target = Some(Target {
                path: url.target(),
                origin: format!("{}://{}", url.scheme, url.host),
            });
        }
        // Only the connection is made from this URI; Tap sends the real target.
        let req = req.uri(format!("{}://{}/", url.scheme, url.host));
        let built = |e: http::Error| NetError {
            msg: e.to_string(),
            timeout: false,
            transient: false,
        };
        let result = match body {
            Some(Payload::Bytes(bytes)) => self.agent.run(req.body(bytes).map_err(built)?),
            Some(Payload::Upload(upload)) => {
                let mut reader = (upload.open)().map_err(ureq::Error::Io)?;
                let req = req.header("Content-Length", upload.length);
                let body = ureq::SendBody::from_reader(&mut *reader);
                self.agent.run(req.body(body).map_err(built)?)
            }
            // A download may take as long as it needs: only the wait for the answer and each
            // pause in it are limited.
            None if sink.is_some() => {
                let req = req.body(()).map_err(built)?;
                let limit = Some(self.timeout);
                let config = self.agent.configure_request(req).timeout_global(None);
                let config = config.timeout_connect(limit).timeout_recv_response(limit);
                self.agent.run(config.timeout_per_read(limit).build())
            }
            None => self.agent.run(req.body(()).map_err(built)?),
        };
        let mut resp = result.map_err(NetError::from)?;
        let line = {
            let wire = self.wire.lock().unwrap_or_else(PoisonError::into_inner);
            wire.status_line.clone()
        };
        let (proto, status) = line.split_once(' ').unwrap_or(("HTTP/1.1", ""));
        let code = resp.status().as_u16();
        let mut headers: Headers = resp
            .headers()
            .iter()
            .map(|(n, v)| {
                (
                    canonical(n.as_str()),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .filter(|(n, _)| n != "Transfer-Encoding" && n != "Trailer")
            .collect();
        let mut received = vec![];
        let mut cut = None;
        let packed = headers
            .iter()
            .any(|(n, v)| n == "Content-Encoding" && v.eq_ignore_ascii_case("gzip"));
        let sink = sink.filter(|_| (200..300).contains(&code));
        let streamed = sink.is_some();
        if let Some(sink) = sink {
            let body = resp.body_mut().with_config().limit(u64::MAX).reader();
            cut = if gzip && packed {
                sink.fill(flate2::read::MultiGzDecoder::new(body))
            } else {
                sink.fill(body)
            }
            .err();
        } else if method != "HEAD" {
            let body = resp.body_mut().with_config().limit(u64::MAX);
            cut = body.reader().read_to_end(&mut received).err();
        }
        if gzip && packed && !streamed {
            headers.retain(|(n, _)| n != "Content-Encoding" && n != "Content-Length");
            let packed = std::mem::take(&mut received);
            if !packed.is_empty() {
                let mut plain = flate2::read::MultiGzDecoder::new(&packed[..]);
                let broken = plain.read_to_end(&mut received).err();
                cut = cut.or(broken);
            }
        }
        Ok(Response {
            proto: proto.into(),
            code,
            status: match status.trim_start() {
                "" => code.to_string(),
                s => s.into(),
            },
            headers: join_headers(headers),
            received,
            cut: cut.map(ureq::Error::from),
        })
    }

    /// Sends a request and follows its redirects as Go's client does. Refuses one that leaves
    /// https, or that leaves the service URL while there is a token.
    fn follow(
        &self,
        method: &str,
        url: &str,
        headers: &Headers,
        body: Option<Payload>,
        mut sink: Option<&mut Sink>,
    ) -> std::result::Result<Response, NetError> {
        let fail = |url: &str, e: NetError| NetError {
            msg: format!("{} {}: {}", verb(method), quoted(url), e.msg),
            ..e
        };
        let refuse = |url: &str, msg: String| {
            fail(
                url,
                NetError {
                    msg,
                    timeout: false,
                    transient: false,
                },
            )
        };
        let mut url = Url::parse(url).map_err(|msg| NetError {
            msg,
            timeout: false,
            transient: false,
        })?;
        for (name, _) in headers {
            if name.is_empty() || !name.chars().all(token_char) {
                let why = format!("net/http: invalid header field name {}", quoted(name));
                return Err(refuse(&url.to_string(), why));
            }
        }
        let own_referer = headers.iter().any(|(n, _)| n == "Referer");
        let (mut hop, mut headers, mut body) = (method.to_string(), headers.clone(), body);
        let mut hops = 0;
        loop {
            let resp = self
                .round_trip(&hop, &url, &headers, body, sink.as_deref_mut())
                .map_err(|e| fail(&url.to_string(), e))?;
            let location = resp.header("Location").to_string();
            if !matches!(resp.code, 301 | 302 | 303 | 307 | 308) || location.is_empty() {
                return Ok(resp);
            }
            hops += 1;
            let next = url.join(&location).map_err(|e| {
                let why = format!("failed to parse Location header {}: {e}", quoted(&location));
                refuse(&url.to_string(), why)
            })?;
            if resp.code < 307 {
                if hop != "GET" && hop != "HEAD" {
                    hop = "GET".into();
                }
                body = None;
                headers.retain(|(n, _)| {
                    !matches!(
                        n.as_str(),
                        "Content-Encoding"
                            | "Content-Language"
                            | "Content-Location"
                            | "Content-Type"
                    )
                });
            }
            if !next.host.eq_ignore_ascii_case(&url.host) {
                headers.retain(|(n, _)| {
                    !matches!(
                        n.as_str(),
                        "Cookie" | "Cookie2" | "Proxy-Authorization" | "Proxy-Authenticate"
                    )
                });
            }
            if !own_referer {
                headers.retain(|(n, _)| n != "Referer");
                if url.scheme != "https" || next.scheme != "http" {
                    headers.push(("Referer".into(), url.to_string()));
                }
            }
            let why = if hops >= 10 {
                "stopped after 10 redirects".into()
            } else if url.scheme == "https" && next.scheme != "https" {
                format!("refusing redirect from https to {}", next.redacted())
            } else if !self.token.is_empty() && !self.in_scope(&next) {
                format!(
                    "refusing redirect to {}, outside {}",
                    next.redacted(),
                    self.base
                )
            } else if !next.user.is_empty() {
                "refusing redirect to a URL with credentials".into()
            } else {
                String::new()
            };
            if !why.is_empty() {
                return Err(refuse(&location, why));
            }
            url = next;
        }
    }

    fn trace(&self, text: &str) {
        let hidden = if self.token.is_empty() {
            text.into()
        } else {
            text.replace(&self.token, REDACTED)
        };
        let _ = std::io::stderr().write_all(hidden.as_bytes());
    }

    /// Sends `path` (under the service URL). A GET or HEAD is sent up to three times while the
    /// connection fails or the server answers 429, 502, 503 or 504; a write is sent once.
    pub fn send(
        &self,
        method: &str,
        path: &str,
        headers: &Headers,
        body: Option<&[u8]>,
    ) -> Result<Response> {
        if method.is_empty() || !method.chars().all(token_char) {
            let why = format!("net/http: invalid method {}", quoted(method));
            return Err(Fault::Other(why));
        }
        let url = format!("{}{path}", self.base);
        let last = if matches!(method, "GET" | "HEAD") {
            3
        } else {
            1
        };
        let mut attempt = 1;
        loop {
            // Jitter, not a secret.
            let jitter = u64::from(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.subsec_nanos()),
            );
            let half = 250_000_000 * attempt;
            let mut wait = Duration::from_nanos(half + jitter % (half + 1));
            let result = self.follow(method, &url, headers, body.map(Payload::Bytes), None);
            let why = match &result {
                Ok(r) if attempt < last && matches!(r.code, 429 | 502 | 503 | 504) => {
                    match retry_after(r.header("Retry-After")) {
                        Some(asked) if asked > Duration::from_secs(30) => String::new(),
                        asked => {
                            wait = asked.unwrap_or(wait);
                            format!("HTTP {}", r.code)
                        }
                    }
                }
                Err(e) if attempt < last && e.transient => e.msg.clone(),
                _ => String::new(),
            };
            if why.is_empty() {
                return result.map_err(|e| self.unanswered(e, method, &url));
            }
            attempt += 1;
            if self.debug {
                self.trace(&format!(
                    "* Retrying {method} {} in {} (attempt {attempt} of {last}): {why}\n\n",
                    url.split('?').next().unwrap_or_default(),
                    go_duration(wait)
                ));
            }
            sleep(wait);
        }
    }

    fn unanswered(&self, e: NetError, method: &str, url: &str) -> Fault {
        if e.timeout {
            self.timed_out(method, url.split(['?', '#']).next().unwrap_or_default())
        } else {
            Fault::Other(e.msg)
        }
    }

    fn timed_out(&self, method: &str, url: &str) -> Fault {
        Fault::Other(format!(
            "{method} {url}: request timed out after {} (YTRACK_TIMEOUT)",
            go_duration(self.timeout)
        ))
    }

    /// "; <host> chosen <why>", for a message that already names the host, when another one could
    /// have been meant, else "".
    pub fn hint(&self) -> String {
        let named = self
            .from
            .strip_prefix(" from ")
            .and_then(|f| f.strip_suffix(')'));
        let parts = named.and_then(|f| f.split_once(" (chosen "));
        parts.map_or(String::new(), |(host, why)| {
            format!("; {host} chosen {why}")
        })
    }

    /// Turns any answer but a 2xx into a Fault.
    pub fn check(&self, r: &Response) -> Result<()> {
        if r.ok() {
            return Ok(());
        }
        let e: ErrorBody = serde_json::from_slice(&r.received).unwrap_or_default();
        let (code, desc) = (
            e.error.unwrap_or_default(),
            e.error_description.unwrap_or_default(),
        );
        let msg = match (desc.as_str(), code.as_str()) {
            ("", "") => r
                .status
                .strip_prefix(&r.code.to_string())
                .unwrap_or(&r.status)
                .trim()
                .into(),
            ("", code) => code.into(),
            (desc, code) if code.is_empty() || code == desc => desc.into(),
            (desc, code) => format!("{desc} ({code})"),
        };
        let head = format!("HTTP {}{}", r.code, self.from);
        Err(Fault::Api {
            status: r.code,
            code,
            msg: if msg.is_empty() {
                head
            } else {
                format!("{head}: {msg}")
            },
        })
    }

    /// The body of a successful answer; any other status is a Fault.
    pub fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<Vec<u8>> {
        let mut headers = vec![];
        if body.is_some() {
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        let r = self.send(method, path, &headers, body.map(str::as_bytes))?;
        self.check(&r)?;
        self.whole(r, method, path)
    }

    /// The body of an answer, or a Fault that says how reading it failed.
    fn whole(&self, r: Response, method: &str, path: &str) -> Result<Vec<u8>> {
        let why = match (r.body(), &r.cut) {
            (Ok(_), _) => return Ok(r.received),
            (_, Some(ureq::Error::Timeout(_))) => {
                let short = path.split('?').next().unwrap_or_default();
                let f = self.timed_out(method, &format!("{}{short}", self.base));
                f.message().to_string()
            }
            (Err(why), _) => why,
        };
        Err(Fault::Other(format!("decoding {path} response: {why}")))
    }

    pub fn json<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<T> {
        decode(path, &self.call(method, path, body)?, &mut vec![])
    }

    /// POSTs a body that is read while it is sent.
    pub fn upload(&self, path: &str, body: &Upload) -> Result<Vec<u8>> {
        let headers = vec![("Content-Type".into(), body.content_type.clone())];
        let url = format!("{}{path}", self.base);
        let r = self
            .follow("POST", &url, &headers, Some(Payload::Upload(body)), None)
            .map_err(|e| self.unanswered(e, "POST", &url))?;
        self.check(&r)?;
        self.whole(r, "POST", path)
    }

    /// Writes the file at `reference`, a URL the server gave, to `to` and returns its size.
    ///
    /// The reference is absolute or a path from the server's root, which includes the service path.
    /// One on another origin, or with credentials, is refused and not fetched. A download is not
    /// tried again.
    pub fn download(&self, reference: &str, to: &mut dyn Write) -> Result<u64> {
        let invalid = |e: String| Fault::Other(format!("invalid file URL: {e}"));
        let base = Url::parse(&self.base).map_err(invalid)?;
        let url = base.join(reference).map_err(invalid)?;
        let refuse = |why: &str| {
            let shown = url.redacted();
            Err(Fault::Other(format!(
                "refusing to download from {shown}{why}"
            )))
        };
        if !matches!(url.scheme.as_str(), "http" | "https") {
            return refuse(": not http(s)");
        }
        if !url.user.is_empty() {
            return refuse(": the URL holds credentials");
        }
        if url.scheme != base.scheme || !url.host.eq_ignore_ascii_case(&base.host) {
            return refuse(&format!(": outside {}", base.redacted()));
        }
        let url = url.to_string();
        let headers = vec![("Accept".into(), "*/*".into())];
        let mut sink = Sink { to, written: 0 };
        let r = self
            .follow("GET", &url, &headers, None, Some(&mut sink))
            .map_err(|e| self.unanswered(e, "GET", &url))?;
        self.check(&r)?;
        match (r.body(), &r.cut) {
            (Ok(_), _) => Ok(sink.written),
            (_, Some(ureq::Error::Timeout(_))) => {
                Err(self.timed_out("GET", url.split('?').next().unwrap_or_default()))
            }
            (Err(why), _) => Err(Fault::Other(why)),
        }
    }

    /// Reads the collection at `path`, which has a query already, from item `skip` on: `limit`
    /// items, or all of them for 0. `take` gets each page and how many of its items are wanted, and
    /// returns how many it had. A server may cap $top, so a short first page does not end the walk.
    pub fn pages(
        &self,
        path: &str,
        mut skip: usize,
        limit: usize,
        mut take: impl FnMut(&str, &[u8], usize) -> Result<usize>,
    ) -> Result<()> {
        const PAGE: usize = 100;
        let (mut left, mut cap, mut first) = (limit, PAGE, true);
        let started = Instant::now();
        loop {
            if started.elapsed() > self.timeout * 10 {
                let after = go_duration(self.timeout * 10);
                return Err(Fault::Other(format!(
                    "paginated request stopped after {after} (10 times the request timeout)"
                )));
            }
            let top = if limit > 0 { left.min(PAGE) } else { PAGE };
            let path = format!("{path}&$skip={skip}&$top={top}");
            let body = self.call("GET", &path, None)?;
            let wanted = if limit > 0 { left } else { usize::MAX };
            let n = take(&path, &body, wanted)?;
            left = left.saturating_sub(n);
            if (limit > 0 && left == 0) || n == 0 || (!first && n < top.min(cap)) {
                return Ok(());
            }
            if first {
                cap = top.min(n);
            }
            first = false;
            skip += n;
        }
    }
}

impl Sink<'_> {
    fn fill(&mut self, mut from: impl Read) -> std::io::Result<()> {
        let mut part = vec![0; 64 << 10];
        loop {
            match from.read(&mut part) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    self.to.write_all(&part[..n])?;
                    self.written += n as u64;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

/// The first JSON value of a response, as Go's decoder reads it: what follows is ignored, and half
/// a surrogate pair or a byte that is not UTF-8 becomes U+FFFD. `mended` holds the text when it had
/// to be changed for that.
pub fn decode<'a, T: Deserialize<'a>>(
    path: &str,
    body: &'a [u8],
    mended: &'a mut Vec<u8>,
) -> Result<T> {
    fn first<'a, T: Deserialize<'a>>(text: &'a [u8]) -> serde_json::Result<T> {
        T::deserialize(&mut serde_json::Deserializer::from_slice(text))
    }
    if let Ok(v) = first(body) {
        return Ok(v);
    }
    let fail = |why: String| Fault::Other(format!("decoding {path} response: {why}"));
    let mut reader = Reader::new(body);
    if reader.peek().is_none() {
        return Err(fail("EOF".into()));
    }
    let mut text = String::new();
    reader
        .value(0)
        .map(|v| match v {
            // Go leaves an object empty for null.
            Json::Null => text.push_str("{}"),
            v => prettify(&mut text, &v, "", false, Escape::Go, 0),
        })
        .map_err(|e| {
            fail(if e == "unexpected end of JSON input" {
                "unexpected EOF".into()
            } else {
                e
            })
        })?;
    *mended = text.into_bytes();
    first(mended).map_err(|e| fail(format!("json: {e}")))
}

const REDACTED: &str = "[REDACTED]";

/// Sorted by name, a repeated name once with its values joined.
fn join_headers(mut headers: Headers) -> Headers {
    headers.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out: Headers = vec![];
    for (name, value) in headers {
        match out.last_mut() {
            Some((n, v)) if *n == name => *v += &format!(", {value}"),
            _ => out.push((name, value)),
        }
    }
    out
}

/// Headers for the debug log; of a credential only its scheme, such as Bearer, is shown.
fn header_lines(prefix: &str, headers: &Headers) -> String {
    let mut out = String::new();
    for (name, value) in headers {
        let hidden = match name.as_str() {
            "Authorization" | "Cookie" | "Set-Cookie" | "Proxy-Authorization" => {
                match value.split_once(' ') {
                    Some((scheme, _)) if !scheme.contains(['=', ';']) => {
                        format!("{scheme} {REDACTED}")
                    }
                    _ => REDACTED.into(),
                }
            }
            _ => value.clone(),
        };
        out += &format!("{prefix}{name}: {hidden}\n");
    }
    out
}

/// A method as Go's url.Error words it: Get, Post.
fn verb(method: &str) -> String {
    let (first, rest) = method.split_at(method.len().min(1));
    format!("{first}{}", rest.to_ascii_lowercase())
}

/// A Retry-After header: seconds or an HTTP date. A date in the past is no wait.
fn retry_after(h: &str) -> Option<Duration> {
    let h = h.trim();
    if h.is_empty() {
        return None;
    }
    if h.bytes().all(|b| b.is_ascii_digit()) {
        return Some(Duration::from_secs(h.parse().unwrap_or(u64::MAX)));
    }
    // Sun, 06 Nov 1994 08:49:37 GMT
    let words: Vec<&str> = h.split([' ', ':']).collect();
    let [_, day, month, year, hour, minute, second, "GMT"] = words[..] else {
        return None;
    };
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let month = MONTHS.find(month).filter(|i| i % 3 == 0)? as i64 / 3 + 1;
    let n = |s: &str| s.parse::<i64>().ok();
    // Howard Hinnant's civil-to-days algorithm.
    let y = n(year)? - i64::from(month <= 2);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + n(day)? - 1;
    let days = y.div_euclid(400) * 146_097 + y.rem_euclid(400) * 365 + y.rem_euclid(400) / 4
        - y.rem_euclid(400) / 100
        + doy
        - 719_468;
    let at = days * 86_400 + n(hour)? * 3600 + n(minute)? * 60 + n(second)?;
    Some(Duration::from_millis(
        u64::try_from(at * 1000 - now_ms()).unwrap_or(0),
    ))
}

impl From<ureq::Error> for NetError {
    fn from(e: ureq::Error) -> NetError {
        let error = |msg: String, transient| NetError {
            msg,
            timeout: false,
            transient,
        };
        match e {
            ureq::Error::Timeout(_) => NetError {
                msg: "context deadline exceeded (Client.Timeout exceeded while awaiting headers)"
                    .into(),
                timeout: true,
                transient: false,
            },
            ureq::Error::Other(e) => match e.downcast::<DialError>() {
                Ok(d) => NetError {
                    msg: d.msg,
                    timeout: d.timeout,
                    transient: d.transient,
                },
                Err(e) => error(e.to_string(), false),
            },
            ureq::Error::Io(e) => match e.kind() {
                ErrorKind::UnexpectedEof => error("EOF".into(), true),
                ErrorKind::ConnectionReset => {
                    error("read tcp: read: connection reset by peer".into(), true)
                }
                ErrorKind::BrokenPipe => error("write tcp: write: broken pipe".into(), true),
                // rustls reports a refused certificate this way.
                ErrorKind::InvalidData => {
                    let own = e.get_ref().and_then(|e| e.downcast_ref());
                    error(own.map_or(e.to_string(), tls_message), false)
                }
                _ => error(e.to_string(), true),
            },
            ureq::Error::Rustls(e) => error(tls_message(&e), false),
            e => error(e.to_string(), false),
        }
    }
}

/// Go's words for a failed handshake.
fn tls_message(e: &rustls::Error) -> String {
    let rustls::Error::InvalidCertificate(why) = e else {
        return format!("tls: {e}");
    };
    let period = |time: &UnixTime, side: &str, limit: &UnixTime| {
        let at = |t: &UnixTime| rfc3339(t.as_secs() as i64 * 1000);
        format!(
            "certificate has expired or is not yet valid: current time {} is {side} {}",
            at(time),
            at(limit)
        )
    };
    let why = match why {
        // The second: an authority of that name is trusted, but it did not sign this.
        CertificateError::UnknownIssuer | CertificateError::BadSignature => {
            "certificate signed by unknown authority".into()
        }
        CertificateError::InvalidPurpose | CertificateError::InvalidPurposeContext { .. } => {
            "certificate specifies an incompatible key usage".into()
        }
        CertificateError::ExpiredContext { time, not_after } => period(time, "after", not_after),
        CertificateError::NotValidYetContext { time, not_before } => {
            period(time, "before", not_before)
        }
        CertificateError::NotValidForNameContext {
            expected,
            presented,
        } => {
            let host = expected.to_str();
            let ip = matches!(expected, ServerName::IpAddress(_));
            // Written as DnsName("example.com") and IpAddress(10.0.0.1).
            let kind = if ip { "IpAddress(" } else { "DnsName(" };
            let names: Vec<&str> = presented
                .iter()
                .filter_map(|n| n.strip_prefix(kind)?.strip_suffix(')'))
                .map(|n| n.trim_matches('"'))
                .collect();
            match (names.is_empty(), ip) {
                (true, true) => format!(
                    "cannot validate certificate for {host} because it doesn't contain any IP SANs"
                ),
                (true, false) => {
                    format!("certificate is not valid for any names, but wanted to match {host}")
                }
                _ => format!("certificate is valid for {}, not {host}", names.join(", ")),
            }
        }
        // errSecNotTrusted, which rustls-platform-verifier passes on as it is.
        CertificateError::Other(e) if e.to_string().ends_with("-67843") => {
            "certificate signed by unknown authority".into()
        }
        other => other.to_string(),
    };
    format!("tls: failed to verify certificate: x509: {why}")
}

/// A connection that could not be made.
#[derive(Debug)]
struct DialError {
    msg: String,
    timeout: bool,
    transient: bool,
}

impl fmt::Display for DialError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for DialError {}

impl DialError {
    fn into_ureq(self) -> ureq::Error {
        ureq::Error::Other(Box::new(self))
    }

    fn fixed(msg: impl Into<String>) -> ureq::Error {
        DialError {
            msg: msg.into(),
            timeout: false,
            transient: false,
        }
        .into_ureq()
    }
}

/// The cryptography for TLS. X25519 comes before the NIST curves: rustls sends key shares for the
/// first post-quantum and the first classical group, and X25519's is part of the hybrid one, so it
/// costs nothing. With P-384 second, as in rustls's own order, every connection would compute one.
fn tls_provider() -> Arc<CryptoProvider> {
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = vec![
        aws_lc_rs::kx_group::X25519MLKEM768,
        aws_lc_rs::kx_group::X25519,
        aws_lc_rs::kx_group::SECP256R1,
        aws_lc_rs::kx_group::SECP384R1,
    ];
    Arc::new(provider)
}

/// Dial resolves names itself, since a proxy resolves them instead when there is one.
#[derive(Debug)]
struct NoResolver;

impl Resolver for NoResolver {
    fn resolve(
        &self,
        _: &http::Uri,
        _: &Config,
        _: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        Ok(self.empty())
    }
}

struct Proxy {
    scheme: String,
    host: String,
    port: u16,
    /// user:password, unescaped.
    user: Option<String>,
}

impl Proxy {
    fn parse(s: &str) -> Option<Proxy> {
        let known = ["http", "https", "socks5", "socks5h"];
        let (scheme, rest) = match s.split_once("://") {
            Some((scheme, rest)) if known.contains(&scheme.to_ascii_lowercase().as_str()) => {
                (scheme.to_ascii_lowercase(), rest)
            }
            _ => ("http".to_string(), s),
        };
        let authority = rest.split(['/', '?', '#']).next()?;
        let (user, address) = match authority.rsplit_once('@') {
            Some((u, a)) => (Some(unescape(u)), a),
            None => (None, authority),
        };
        let port = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => 1080,
        };
        let (host, port) = split_port(address, port)?;
        (!host.is_empty()).then_some(Proxy {
            scheme,
            host,
            port,
            user,
        })
    }

    /// The proxy Go would use for a URL: HTTP_PROXY or HTTPS_PROXY by its scheme, never for
    /// loopback nor for a host NO_PROXY names.
    fn for_url(scheme: &str, host: &str, port: u16) -> std::result::Result<Option<Proxy>, String> {
        let either = |a: &str, b: &str| {
            let v = env(a);
            if v.is_empty() { env(b) } else { v }
        };
        let given = if scheme == "https" {
            either("HTTPS_PROXY", "https_proxy")
        } else {
            either("HTTP_PROXY", "http_proxy")
        };
        if given.is_empty() {
            return Ok(None);
        }
        let excluded = either("NO_PROXY", "no_proxy");
        if skips_proxy(&excluded, host, port) {
            return Ok(None);
        }
        if scheme == "http" && !env("REQUEST_METHOD").is_empty() {
            return Err("refusing to use HTTP_PROXY value in CGI environment; see golang.org/s/cgihttpproxy".into());
        }
        Ok(Proxy::parse(&given))
    }

    fn credentials(&self) -> Option<String> {
        let user = self.user.as_ref()?;
        let user = if user.contains(':') {
            user.clone()
        } else {
            format!("{user}:")
        };
        Some(format!("Basic {}", BASE64_STANDARD.encode(user)))
    }
}

pub fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < b.len() {
        let code = (b[i] == b'%')
            .then(|| b.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// host, host:port, [v6] or [v6]:port; the host without brackets.
fn split_port(address: &str, default: u16) -> Option<(String, u16)> {
    if let Some(rest) = address.strip_prefix('[') {
        let (host, rest) = rest.split_once(']')?;
        let port = match rest.strip_prefix(':') {
            Some(p) if !p.is_empty() => p.parse().ok()?,
            _ => default,
        };
        return Some((host.into(), port));
    }
    match address.split_once(':') {
        Some((host, "")) => Some((host.into(), default)),
        Some((host, port)) => Some((host.into(), port.parse().ok()?)),
        None => Some((address.into(), default)),
    }
}

/// Whether a request to host:port goes direct: loopback always does, then NO_PROXY's entries.
fn skips_proxy(no_proxy: &str, host: &str, port: u16) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let ip: Option<IpAddr> = host.parse().ok();
    if host == "localhost" || ip.is_some_and(|ip| ip.to_canonical().is_loopback()) {
        return true;
    }
    for entry in no_proxy.split(',') {
        let entry = entry.trim().to_ascii_lowercase();
        if entry == "*" {
            return true;
        }
        if entry.is_empty() {
            continue;
        }
        if let Some((net, bits)) = entry.split_once('/')
            && let (Ok(net), Ok(bits)) = (net.parse::<IpAddr>(), bits.parse::<u32>())
        {
            if ip.is_some_and(|ip| in_network(ip, net, bits)) {
                return true;
            }
            continue;
        }
        let (name, only) = if entry.parse::<IpAddr>().is_ok() {
            (entry.clone(), 0)
        } else {
            split_port(&entry, 0).unwrap_or((entry.clone(), 0))
        };
        if name.is_empty() || (only != 0 && only != port) {
            continue;
        }
        if let Ok(own) = name.parse::<IpAddr>() {
            if ip.is_some_and(|ip| ip.to_canonical() == own.to_canonical()) {
                return true;
            }
            continue;
        }
        let name = name
            .strip_prefix('*')
            .filter(|n| n.starts_with('.'))
            .unwrap_or(&name);
        let below = if name.starts_with('.') {
            name.to_string()
        } else {
            format!(".{name}")
        };
        if host.ends_with(&below) || host == name {
            return true;
        }
    }
    false
}

fn in_network(ip: IpAddr, net: IpAddr, bits: u32) -> bool {
    let shifted = |v: u128, width: u32| v.checked_shr(width - bits.min(width)).unwrap_or(0);
    match (ip.to_canonical(), net) {
        (IpAddr::V4(a), IpAddr::V4(b)) if bits <= 32 => {
            shifted(u32::from(a).into(), 32) == shifted(u32::from(b).into(), 32)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if bits <= 128 => {
            shifted(a.into(), 128) == shifted(b.into(), 128)
        }
        _ => false,
    }
}

fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Runs `f` on a thread, for at most `limit`.
fn within<T: Send + 'static>(limit: Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = channel();
    std::thread::spawn(move || tx.send(f()));
    rx.recv_timeout(limit).ok()
}

/// Connects as Go's dialer does: the addresses of the first one's family in turn and, 300 ms
/// later or when those fail, the other family's at the same time.
fn dial_tcp(host: &str, port: u16, limit: Duration) -> std::result::Result<TcpStream, DialError> {
    let until = Instant::now() + limit;
    let late = |address: &str| DialError {
        msg: format!("dial tcp {address}: i/o timeout"),
        timeout: true,
        transient: true,
    };
    let addrs: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => {
            let name = host.to_string();
            match within(limit, move || (name.as_str(), port).to_socket_addrs()) {
                Some(Ok(found)) => found.collect(),
                Some(Err(_)) => vec![],
                None => return Err(late(&host_port(host, port))),
            }
        }
    };
    let Some(first) = addrs.first().copied() else {
        return Err(DialError {
            msg: format!("dial tcp: lookup {host}: no such host"),
            timeout: false,
            transient: false,
        });
    };
    let (main, other): (Vec<_>, Vec<_>) = addrs
        .into_iter()
        .partition(|a| a.is_ipv4() == first.is_ipv4());
    let try_all = move |addrs: Vec<SocketAddr>| {
        let mut failed = None;
        for (i, a) in addrs.iter().enumerate() {
            let left = until.saturating_duration_since(Instant::now()) / (addrs.len() - i) as u32;
            if left.is_zero() {
                break;
            }
            match TcpStream::connect_timeout(a, left) {
                Ok(s) => return Ok(s),
                Err(e) => {
                    failed.get_or_insert((*a, e));
                }
            }
        }
        Err(failed)
    };
    let result = if other.is_empty() {
        try_all(main)
    } else {
        let (tx, rx) = channel();
        let start = |addrs: Vec<SocketAddr>, main: bool| {
            let tx = tx.clone();
            std::thread::spawn(move || tx.send((main, try_all(addrs))));
        };
        start(main, true);
        let mut waiting = Some(other);
        let (mut running, mut failure) = (1, None);
        loop {
            let pause = if waiting.is_some() {
                Duration::from_millis(300)
            } else {
                until.saturating_duration_since(Instant::now())
            };
            match rx.recv_timeout(pause) {
                Ok((_, Ok(s))) => break Ok(s),
                Ok((main, Err(e))) => {
                    running -= 1;
                    if main || failure.is_none() {
                        failure = Some(e);
                    }
                }
                Err(RecvTimeoutError::Timeout) if waiting.is_none() => break Err(None),
                Err(_) => {}
            }
            if let Some(addrs) = waiting.take() {
                start(addrs, false);
                running += 1;
            } else if running == 0 {
                break Err(failure.flatten());
            }
        }
    };
    let stream = result.map_err(|failed| match failed {
        Some((a, e)) if e.kind() != ErrorKind::TimedOut => DialError {
            msg: format!(
                "dial tcp {a}: {}: {}",
                if cfg!(windows) {
                    "connectex"
                } else {
                    "connect"
                },
                os_message(&e)
            ),
            timeout: false,
            transient: true,
        },
        Some((a, _)) => late(&a.to_string()),
        None => late(&first.to_string()),
    })?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

/// The system's text for an error, as Go prints it: lower case, without the error number.
fn os_message(e: &std::io::Error) -> String {
    let text = e.to_string();
    let text = text.split(" (os error").next().unwrap_or_default();
    if cfg!(windows) {
        text.into()
    } else {
        verb(text).to_lowercase()
    }
}

/// Opens the connection for a request: direct, or through the proxy the environment names.
#[derive(Debug)]
struct Dial;

impl Connector<()> for Dial {
    type Out = Box<dyn Transport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _: Option<()>,
    ) -> std::result::Result<Option<Self::Out>, ureq::Error> {
        let tls = details.needs_tls();
        let scheme = if tls { "https" } else { "http" };
        let authority = details.uri.authority().map_or("", |a| a.as_str());
        let (host, port) = split_port(authority, if tls { 443 } else { 80 })
            .ok_or_else(|| DialError::fixed(format!("invalid port in {authority}")))?;
        let limit = (*details.timeout.after).min(Duration::from_secs(30));
        let open = |host: &str, port| {
            let result = dial_tcp(host, port, limit);
            // Out of the request's own time, not only of the dialer's: not worth another try.
            result.map_err(|e| DialError {
                transient: e.transient && !(e.timeout && limit < Duration::from_secs(30)),
                ..e
            })
        };
        let proxy = Proxy::for_url(scheme, &host, port).map_err(DialError::fixed)?;
        let Some(proxy) = proxy else {
            let stream = open(&host, port).map_err(DialError::into_ureq)?;
            return Ok(Some(Box::new(Tcp::new(stream, details.config))));
        };
        let socks = proxy.scheme.starts_with("socks");
        let stream = open(&proxy.host, proxy.port).map_err(|e| {
            let msg = if socks {
                format!(
                    "socks connect tcp {}->{}: {}",
                    host_port(&proxy.host, proxy.port),
                    host_port(&host, port),
                    e.msg
                )
            } else {
                format!("proxyconnect tcp: {}", e.msg)
            };
            DialError {
                msg,
                transient: !e.timeout,
                ..e
            }
            .into_ureq()
        })?;
        if socks {
            let stream = socks_connect(stream, &proxy, &host, port, limit).map_err(|e| {
                DialError::fixed(format!(
                    "socks connect tcp {}->{}: {e}",
                    host_port(&proxy.host, proxy.port),
                    host_port(&host, port)
                ))
            })?;
            return Ok(Some(Box::new(Tcp::new(stream, details.config))));
        }
        let mut link: Box<dyn Transport> = Box::new(Tcp::new(stream, details.config));
        if proxy.scheme == "https" {
            let uri: http::Uri = format!("https://{}/", host_port(&proxy.host, proxy.port))
                .parse()
                .map_err(|_| DialError::fixed("invalid proxy address"))?;
            let to_proxy = ConnectionDetails {
                uri: &uri,
                addrs: details.resolver.empty(),
                resolver: details.resolver,
                config: details.config,
                request_level: details.request_level,
                now: details.now,
                timeout: details.timeout,
                current_time: details.current_time.clone(),
                run_connector: details.run_connector.clone(),
                register_shutdown: details.register_shutdown.clone(),
            };
            if let Some(t) = RustlsConnector::default().connect(&to_proxy, Some(link))? {
                link = Box::new(t);
            } else {
                return Ok(None);
            }
        }
        if tls {
            link = tunnel(link, details, &proxy, &host_port(&host, port))?;
        }
        Ok(Some(Box::new(Proxied(link))))
    }
}

/// TLS with the system's trusted certificates.
///
/// Go accepts a server certificate that is a CA itself when the system trusts that very
/// certificate, which is common on self-hosted servers. rustls's checks refuse any CA used that way,
/// so where ytrack uses them the connection is made again with OwnCertificate.
#[derive(Debug, Default)]
struct Tls(RustlsConnector);

impl Connector<Box<dyn Transport>> for Tls {
    type Out = Box<dyn Transport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<Box<dyn Transport>>,
    ) -> std::result::Result<Option<Self::Out>, ureq::Error> {
        let again = roots_in_files();
        match self.0.connect(details, chained) {
            Ok(done) => Ok(done.map(|t| Box::new(t) as Self::Out)),
            Err(e) if again && e.to_string().contains("CaUsedAsEndEntity") => {
                let link = Dial.connect(details, None)?;
                link.map(|l| own_certificate(details, l)).transpose()
            }
            Err(e) => Err(e),
        }
    }
}

/// Accepts only a certificate that is itself in the system's trust store, is valid now and for the
/// server's name, and may identify a server.
#[derive(Debug)]
struct OwnCertificate {
    trusted: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for OwnCertificate {
    fn verify_server_cert(
        &self,
        own: &CertificateDer,
        _: &[CertificateDer],
        name: &ServerName,
        _: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if !self.trusted.iter().any(|t| t == own) {
            return Err(CertificateError::UnknownIssuer.into());
        }
        let (from, to, for_servers) = certificate_use(own).ok_or(CertificateError::BadEncoding)?;
        if now < from {
            return Err(CertificateError::NotValidYetContext {
                time: now,
                not_before: from,
            }
            .into());
        }
        if now > to {
            return Err(CertificateError::ExpiredContext {
                time: now,
                not_after: to,
            }
            .into());
        }
        if !for_servers {
            return Err(CertificateError::InvalidPurpose.into());
        }
        verify_server_name(&ParsedCertificate::try_from(own)?, name)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.provider.signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, cert, signed, known)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.provider.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, signed, known)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The first DER element of `b`: its tag, its content and what follows it.
fn der(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (tag, first) = (*b.first()?, usize::from(*b.get(1)?));
    let (start, len) = if first < 0x80 {
        (2, first)
    } else {
        let size = first & 0x7F;
        let bytes = b.get(2..2 + size).filter(|_| (1..=4).contains(&size))?;
        (
            2 + size,
            bytes.iter().fold(0, |n, b| n << 8 | usize::from(*b)),
        )
    };
    let end = start.checked_add(len)?;
    Some((tag, b.get(start..end)?, &b[end..]))
}

/// A certificate's first and last valid time, and whether its extended key usage, if it has one,
/// includes TLS servers.
fn certificate_use(cert: &[u8]) -> Option<(UnixTime, UnixTime, bool)> {
    let (_, whole, _) = der(cert)?;
    let (_, mut rest, _) = der(whole)?;
    // An optional version; then the serial number, the algorithm and the issuer.
    if rest.first() == Some(&0xA0) {
        rest = der(rest)?.2;
    }
    for _ in 0..3 {
        rest = der(rest)?.2;
    }
    let (_, validity, mut rest) = der(rest)?;
    let time = |b: &[u8]| -> Option<UnixTime> {
        let (tag, text, _) = der(b)?;
        let text = std::str::from_utf8(text).ok()?.strip_suffix('Z')?;
        let text = match (tag, text.len()) {
            (0x17, 12) if text < "50" => format!("20{text}"),
            (0x17, 12) => format!("19{text}"),
            (0x18, 14) => text.to_string(),
            _ => return None,
        };
        let n = |at: std::ops::Range<usize>| text.get(at)?.parse::<i64>().ok();
        let days = crate::jq::days(n(0..4)?, n(4..6)?, n(6..8)?);
        let secs = days * 86_400 + n(8..10)? * 3600 + n(10..12)? * 60 + n(12..14)?;
        let secs = u64::try_from(secs).unwrap_or(0);
        Some(UnixTime::since_unix_epoch(Duration::from_secs(secs)))
    };
    let (from, to) = (time(validity)?, time(der(validity)?.2)?);
    let mut for_servers = true;
    while let Some((tag, content, next)) = der(rest) {
        rest = next;
        if tag != 0xA3 {
            continue;
        }
        let mut extensions = der(content)?.1;
        while let Some((_, extension, next)) = der(extensions) {
            extensions = next;
            let (_, id, value) = der(extension)?;
            if id != [0x55, 0x1D, 0x25] {
                continue;
            }
            // Past the optional "critical", an octet string that holds a list of purposes.
            let (tag, mut value, after) = der(value)?;
            if tag == 0x01 {
                value = der(after)?.1;
            }
            let mut purposes = der(value)?.1;
            for_servers = false;
            while let Some((_, purpose, next)) = der(purposes) {
                purposes = next;
                let server = [0x2B, 6, 1, 5, 5, 7, 3, 1];
                for_servers |= purpose == server || purpose == [0x55, 0x1D, 0x25, 0];
            }
        }
    }
    Some((from, to, for_servers))
}

/// Whether certificates are read from files: everywhere but on Windows and Apple's systems, and
/// there when $SSL_CERT_FILE or $SSL_CERT_DIR is set, which then replace the system's.
fn roots_in_files() -> bool {
    !cfg!(any(windows, target_vendor = "apple"))
        || !env("SSL_CERT_FILE").is_empty()
        || !env("SSL_CERT_DIR").is_empty()
}

/// The certificates trusted from files, in the places Go looks in.
fn trusted_certificates() -> Vec<CertificateDer<'static>> {
    let (files, dirs): (&[&str], &[&str]) = if cfg!(any(windows, target_vendor = "apple")) {
        (&[], &[])
    } else {
        (
            &[
                "/etc/ssl/certs/ca-certificates.crt",
                "/etc/pki/tls/certs/ca-bundle.crt",
                "/etc/ssl/ca-bundle.pem",
                "/etc/pki/tls/cacert.pem",
                "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
                "/etc/ssl/cert.pem",
            ],
            &["/etc/ssl/certs", "/etc/pki/tls/certs"],
        )
    };
    let file = match env("SSL_CERT_FILE") {
        own if own.is_empty() => files.iter().map(PathBuf::from).find(|f| f.exists()),
        own => Some(own.into()),
    };
    let dirs: Vec<PathBuf> = match env("SSL_CERT_DIR") {
        own if own.is_empty() => dirs.iter().map(PathBuf::from).collect(),
        own => std::env::split_paths(&own).collect(),
    };
    let in_dirs = dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()));
    file.into_iter()
        .chain(in_dirs)
        .filter_map(|f| CertificateDer::pem_file_iter(f).ok())
        .flatten()
        .filter_map(std::result::Result::ok)
        .collect()
}

/// What decides whether a server is trusted: the system, unless certificates are named by hand on
/// a system that does not read files.
fn root_certs() -> RootCerts {
    if !cfg!(any(windows, target_vendor = "apple")) || !roots_in_files() {
        return RootCerts::PlatformVerifier;
    }
    let trusted = trusted_certificates();
    let trusted = trusted
        .iter()
        .map(|c| ureq::tls::Certificate::from_der(c).to_owned());
    trusted.collect::<Vec<_>>().into()
}

/// A TLS connection to a server whose certificate must pass OwnCertificate.
fn own_certificate(
    details: &ConnectionDetails,
    link: Box<dyn Transport>,
) -> std::result::Result<Box<dyn Transport>, ureq::Error> {
    let provider = tls_provider();
    let verifier = OwnCertificate {
        trusted: trusted_certificates(),
        provider: provider.clone(),
    };
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let host = details.uri.host().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let name = ServerName::try_from(host.to_string())
        .map_err(|_| DialError::fixed(format!("invalid host name {host}")))?;
    let mut tls = ClientConnection::new(Arc::new(config), name)?;
    let mut link = TransportAdapter::new(link, details.current_time.clone());
    link.set_timeout(details.timeout);
    tls.complete_io(&mut link)?;
    let config = details.config;
    Ok(Box::new(Secured {
        stream: StreamOwned::new(tls, link),
        buffers: LazyBuffers::new(config.input_buffer_size(), config.output_buffer_size()),
    }))
}

struct Secured {
    stream: StreamOwned<ClientConnection, TransportAdapter>,
    buffers: LazyBuffers,
}

impl Debug for Secured {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Secured")
    }
}

impl Transport for Secured {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(
        &mut self,
        amount: usize,
        t: NextTimeout,
    ) -> std::result::Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(t);
        self.stream.write_all(&self.buffers.output()[..amount])?;
        Ok(())
    }

    fn await_input(&mut self, t: NextTimeout) -> std::result::Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(t);
        let n = self.stream.read(self.buffers.input_append_buf())?;
        self.buffers.input_appended(n);
        Ok(n > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

/// Asks an HTTP proxy for a connection to `target`.
fn tunnel(
    link: Box<dyn Transport>,
    details: &ConnectionDetails,
    proxy: &Proxy,
    target: &str,
) -> std::result::Result<Box<dyn Transport>, ureq::Error> {
    let mut io = TransportAdapter::new(link, details.current_time.clone());
    io.set_timeout(details.timeout);
    let mut ask = format!(
        "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nUser-Agent: Go-http-client/1.1\r\n"
    );
    if let Some(c) = proxy.credentials() {
        ask += &format!("Proxy-Authorization: {c}\r\n");
    }
    io.write_all((ask + "\r\n").as_bytes())?;
    io.flush()?;
    let mut head = vec![];
    let mut byte = [0];
    // Byte by byte, so nothing the target sends is taken from the tunnel; the adapter buffers.
    while !head.ends_with(b"\r\n\r\n") {
        if io.read(&mut byte)? == 0 {
            return Err(DialError::fixed("unexpected EOF"));
        }
        head.push(byte[0]);
        if head.len() > 1 << 16 {
            return Err(DialError::fixed("the proxy's answer is too long"));
        }
    }
    let head = String::from_utf8_lossy(&head);
    let status = head.lines().next().unwrap_or_default();
    let status = status.split_once(' ').map_or("", |(_, s)| s);
    match status.split_once(' ') {
        _ if status.starts_with("200") => Ok(io.into_inner()),
        Some((_, text)) => Err(DialError::fixed(text)),
        None => Err(DialError::fixed("unknown status code")),
    }
}

/// The SOCKS5 handshake (RFC 1928, 1929); the proxy resolves the name.
fn socks_connect(
    mut s: TcpStream,
    proxy: &Proxy,
    host: &str,
    port: u16,
    limit: Duration,
) -> std::io::Result<TcpStream> {
    let fail = |msg: &str| Err(std::io::Error::other(msg.to_string()));
    s.set_read_timeout(Some(limit))?;
    s.set_write_timeout(Some(limit))?;
    s.write_all(if proxy.user.is_some() {
        &[5, 2, 0, 2]
    } else {
        &[5, 1, 0]
    })?;
    let mut head = [0; 2];
    s.read_exact(&mut head)?;
    if head[0] != 5 {
        return fail(&format!("unexpected protocol version {}", head[0]));
    }
    match (head[1], &proxy.user) {
        (0, _) => {}
        (2, Some(user)) => {
            let (name, password) = user.split_once(':').unwrap_or((user, ""));
            let (Ok(n), Ok(p)) = (u8::try_from(name.len()), u8::try_from(password.len())) else {
                return fail("invalid username/password");
            };
            let mut ask = vec![1, n];
            ask.extend(name.as_bytes());
            ask.push(p);
            ask.extend(password.as_bytes());
            s.write_all(&ask)?;
            s.read_exact(&mut head)?;
            if head[1] != 0 {
                return fail("username/password authentication failed");
            }
        }
        _ => return fail("no acceptable authentication methods"),
    }
    let mut ask = vec![5, 1, 0];
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            ask.push(1);
            ask.extend(ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            ask.push(4);
            ask.extend(ip.octets());
        }
        Err(_) => {
            let Ok(n) = u8::try_from(host.len()) else {
                return fail("FQDN too long");
            };
            ask.extend([3, n]);
            ask.extend(host.as_bytes());
        }
    }
    ask.extend(port.to_be_bytes());
    s.write_all(&ask)?;
    let mut answer = [0; 4];
    s.read_exact(&mut answer)?;
    const WHY: [&str; 9] = [
        "succeeded",
        "general SOCKS server failure",
        "connection not allowed by ruleset",
        "network unreachable",
        "host unreachable",
        "connection refused",
        "TTL expired",
        "command not supported",
        "address type not supported",
    ];
    if answer[1] != 0 {
        let why = WHY.get(usize::from(answer[1])).copied();
        return fail(&why.map_or(format!("unknown code: {}", answer[1]), |w| {
            format!("unknown error {w}")
        }));
    }
    let bound = match answer[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut n = [0];
            s.read_exact(&mut n)?;
            n[0].into()
        }
        _ => return fail("unknown address type"),
    };
    s.read_exact(&mut vec![0; bound + 2])?;
    Ok(s)
}

/// A TCP connection. ureq has its own, but does not offer it to other connectors.
struct Tcp {
    stream: TcpStream,
    buffers: LazyBuffers,
    /// What arrived while a request was still being sent, and how reading it ended.
    early: Vec<u8>,
    end: Option<std::io::Error>,
}

impl Tcp {
    fn new(stream: TcpStream, config: &Config) -> Tcp {
        let buffers = LazyBuffers::new(config.input_buffer_size(), config.output_buffer_size());
        Tcp {
            stream,
            buffers,
            early: vec![],
            end: None,
        }
    }

    /// Takes what has arrived, without waiting. A server that refuses an upload answers and then
    /// resets the connection, and some systems drop an answer that was not read by then.
    fn listen(&mut self) {
        let mut part = [0; 4096];
        while self.end.is_none() && self.early.len() < 1 << 20 {
            match self.stream.read(&mut part) {
                Ok(0) => return,
                Ok(n) => self.early.extend(&part[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(e) => self.end = Some(e),
            }
        }
    }

    /// Writes all of `out` to the stream, which does not block, while listening for an answer.
    fn send(&mut self, amount: usize, t: NextTimeout) -> std::result::Result<(), ureq::Error> {
        let until = time_left(t)?.map(|d| Instant::now() + d);
        let (mut sent, mut pause) = (0, Duration::from_micros(50));
        while sent < amount {
            match self.stream.write(&self.buffers.output()[sent..amount]) {
                Ok(0) => return Err(std::io::Error::from(ErrorKind::WriteZero).into()),
                Ok(n) => {
                    sent += n;
                    pause = Duration::from_micros(50);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    self.listen();
                    if until.is_some_and(|u| Instant::now() >= u) {
                        return Err(ureq::Error::Timeout(t.reason));
                    }
                    sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(5));
                }
                Err(e) => {
                    self.listen();
                    // The answer says more than the failed write, and TLS cannot be read after one.
                    if closed(&e) && !self.early.is_empty() {
                        return Ok(());
                    }
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }
}

impl Debug for Tcp {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Tcp")
    }
}

/// The time left, which the socket options refuse to be zero.
fn time_left(t: NextTimeout) -> std::result::Result<Option<Duration>, ureq::Error> {
    if t.after.is_not_happening() {
        return Ok(None);
    }
    if t.after.is_zero() {
        return Err(ureq::Error::Timeout(t.reason));
    }
    Ok(Some(*t.after))
}

fn io_error(e: std::io::Error, t: NextTimeout) -> ureq::Error {
    match e.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => ureq::Error::Timeout(t.reason),
        _ => e.into(),
    }
}

impl Transport for Tcp {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(
        &mut self,
        amount: usize,
        t: NextTimeout,
    ) -> std::result::Result<(), ureq::Error> {
        self.stream.set_nonblocking(true)?;
        let sent = self.send(amount, t);
        self.stream.set_nonblocking(false)?;
        sent
    }

    fn await_input(&mut self, t: NextTimeout) -> std::result::Result<bool, ureq::Error> {
        let t = t.for_read();
        if !self.early.is_empty() {
            let room = self.buffers.input_append_buf();
            let n = room.len().min(self.early.len());
            room[..n].copy_from_slice(&self.early[..n]);
            self.early.drain(..n);
            self.buffers.input_appended(n);
            return Ok(n > 0);
        }
        if let Some(e) = self.end.take() {
            return Err(e.into());
        }
        let until = time_left(t)?.map(|d| Instant::now() + d);
        loop {
            let left = until.map(|u| u.saturating_duration_since(Instant::now()));
            if left.is_some_and(|l| l.is_zero()) {
                return Err(ureq::Error::Timeout(t.reason));
            }
            match self.stream.set_read_timeout(left) {
                // macOS refuses this once the other side reset the connection, but still reads.
                Err(e) if cfg!(target_vendor = "apple") && e.kind() == ErrorKind::InvalidInput => {}
                done => done?,
            }
            match self.stream.read(self.buffers.input_append_buf()) {
                Ok(n) => {
                    self.buffers.input_appended(n);
                    return Ok(n > 0);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(io_error(e, t)),
            }
        }
    }

    fn is_open(&mut self) -> bool {
        // Nothing should be waiting on an idle connection: bytes or an end mean it is of no use.
        let idle = self.early.is_empty()
            && self.end.is_none()
            && self.stream.set_nonblocking(true).is_ok()
            && matches!(self.stream.read(&mut [0]), Err(e) if e.kind() == ErrorKind::WouldBlock);
        idle && self.stream.set_nonblocking(false).is_ok()
    }
}

/// A connection through an HTTP proxy. `is_tls` is false: any TLS so far is with the proxy.
#[derive(Debug)]
struct Proxied(Box<dyn Transport>);

impl Transport for Proxied {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.0.buffers()
    }

    fn transmit_output(
        &mut self,
        amount: usize,
        t: NextTimeout,
    ) -> std::result::Result<(), ureq::Error> {
        self.0.transmit_output(amount, t)
    }

    fn await_input(&mut self, t: NextTimeout) -> std::result::Result<bool, ureq::Error> {
        self.0.await_input(t)
    }

    fn is_open(&mut self) -> bool {
        self.0.is_open()
    }
}

/// Wraps every finished connection, to send the exact request target and keep the status line.
struct Tap(Arc<Mutex<Wire>>);

impl Debug for Tap {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Tap")
    }
}

impl<In: Transport> Connector<In> for Tap {
    type Out = Tapped;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> std::result::Result<Option<Tapped>, ureq::Error> {
        // An http:// request through an HTTP proxy names the whole URL and carries the login.
        let mut via = None;
        if !details.needs_tls() {
            let authority = details.uri.authority().map_or("", |a| a.as_str());
            via = split_port(authority, 80)
                .and_then(|(host, port)| Proxy::for_url("http", &host, port).ok().flatten())
                .filter(|p| p.scheme.starts_with("http"));
        }
        Ok(chained.map(|inner| Tapped {
            inner: Box::new(inner),
            wire: self.0.clone(),
            whole_url: via.is_some(),
            credentials: via.and_then(|p| p.credentials()),
            fresh: false,
            unsent: None,
        }))
    }
}

struct Tapped {
    inner: Box<dyn Transport>,
    wire: Arc<Mutex<Wire>>,
    whole_url: bool,
    credentials: Option<String>,
    /// A request went out and its status line has not arrived.
    fresh: bool,
    /// Why the server stopped reading a request body. It may have answered before it did.
    unsent: Option<std::io::Error>,
}

impl Debug for Tapped {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Tapped")
    }
}

impl Transport for Tapped {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(
        &mut self,
        amount: usize,
        t: NextTimeout,
    ) -> std::result::Result<(), ureq::Error> {
        let target = {
            let mut wire = self.wire.lock().unwrap_or_else(PoisonError::into_inner);
            wire.target.take()
        };
        let Some(target) = target else {
            if self.unsent.is_some() {
                return Ok(());
            }
            return match self.inner.transmit_output(amount, t) {
                Err(ureq::Error::Io(e)) if closed(&e) => {
                    self.unsent = Some(e);
                    Ok(())
                }
                done => done,
            };
        };
        self.fresh = true;
        let sent = self.inner.buffers().output()[..amount].to_vec();
        let end = sent.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
        let method = sent.split(|b| *b == b' ').next().unwrap_or_default();
        let mut out = method.to_vec();
        out.push(b' ');
        if self.whole_url {
            out.extend(target.origin.as_bytes());
        }
        out.extend(target.path.as_bytes());
        out.extend(b" HTTP/1.1\r\n");
        if let Some(c) = &self.credentials {
            out.extend(format!("Proxy-Authorization: {c}\r\n").as_bytes());
        }
        out.extend(&sent[end..]);
        for part in out.chunks(self.inner.buffers().output().len().max(1)) {
            self.inner.buffers().output()[..part.len()].copy_from_slice(part);
            self.inner.transmit_output(part.len(), t)?;
        }
        Ok(())
    }

    fn await_input(&mut self, t: NextTimeout) -> std::result::Result<bool, ureq::Error> {
        let more = match (self.inner.await_input(t), self.unsent.take()) {
            (Ok(true), unsent) => {
                self.unsent = unsent;
                true
            }
            (_, Some(e)) if self.fresh => return Err(e.into()),
            (done, _) => done?,
        };
        if self.fresh {
            let input = self.inner.buffers().input();
            if let Some(end) = input.windows(2).position(|w| w == b"\r\n") {
                let line = String::from_utf8_lossy(&input[..end]).into_owned();
                // An interim response, such as 100 Continue, comes before the real one.
                if line.split(' ').nth(1).is_none_or(|c| !c.starts_with('1')) {
                    self.fresh = false;
                    let mut wire = self.wire.lock().unwrap_or_else(PoisonError::into_inner);
                    wire.status_line = line;
                }
            }
        }
        Ok(more)
    }

    fn is_open(&mut self) -> bool {
        self.unsent.is_none() && self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

/// Whether a write failed because the other side closed the connection.
fn closed(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
    )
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

/// Go's url.PathEscape.
pub fn escape_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        push_escaped(
            &mut out,
            b,
            b.is_ascii_alphanumeric() || b"-_.~$&+=:@".contains(&b),
        );
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The 16-bit numbers in a list extension of a ClientHello; `skip` finds the next entry.
    fn hello_groups(extension: u16) -> Vec<u16> {
        let config = ClientConfig::builder_with_provider(tls_provider())
            .with_safe_default_protocol_versions()
            .expect("known versions")
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        let name = ServerName::try_from("example.com").expect("a name");
        let mut c = ClientConnection::new(Arc::new(config), name).expect("a client");
        let mut records = vec![];
        c.write_tls(&mut records).expect("a hello");
        let mut b = vec![];
        let mut rest = &records[..];
        while rest.len() > 5 {
            let len = usize::from(u16::from_be_bytes([rest[3], rest[4]]));
            b.extend(&rest[5..5 + len]);
            rest = &rest[5 + len..];
        }
        let two = |at: usize| u16::from_be_bytes([b[at], b[at + 1]]);
        // Header, version, random; then the session, the ciphers and the compression methods.
        let mut at = 4 + 2 + 32;
        at += 1 + usize::from(b[at]);
        at += 2 + usize::from(two(at));
        at += 1 + usize::from(b[at]) + 2;
        while two(at) != extension {
            at += 4 + usize::from(two(at + 2));
        }
        let end = at + 4 + usize::from(two(at + 2));
        at += 6;
        let mut groups = vec![];
        while at < end {
            groups.push(two(at));
            // A key share carries its key.
            at += if extension == 51 {
                4 + usize::from(two(at + 2))
            } else {
                2
            };
        }
        groups
    }

    #[test]
    fn given_a_tls_client_it_computes_no_extra_key_share() {
        let (hybrid, x25519, p256, p384) = (0x11EC, 0x1D, 0x17, 0x18);
        assert_eq!(hello_groups(51), [hybrid, x25519]);
        assert_eq!(hello_groups(10), [hybrid, x25519, p256, p384]);
    }

    #[test]
    fn given_no_proxy_entries_it_matches_hosts_as_go() {
        let direct = |list: &str, host: &str| skips_proxy(list, host, 443);
        assert!(direct("", "localhost") && direct("", "127.0.0.2") && direct("", "::1"));
        assert!(direct("acme.com", "acme.com") && direct("acme.com", "a.acme.com"));
        assert!(!direct("acme.com", "notacme.com") && !direct(".acme.com", "acme.com"));
        assert!(direct("*.acme.com", "a.acme.com") && direct("x, *", "any"));
        assert!(direct("acme.com:443", "acme.com") && !direct("acme.com:80", "acme.com"));
        assert!(direct("10.0.0.0/8", "10.2.3.4") && !direct("10.0.0.0/8", "11.2.3.4"));
        assert!(direct("fd00::/8", "fd12::1") && !direct("10.0.0.0/8", "acme.com"));
    }

    #[test]
    fn given_a_retry_after_it_reads_seconds_and_dates() {
        assert_eq!(retry_after(" 7 "), Some(Duration::from_secs(7)));
        assert_eq!(
            retry_after("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(Duration::ZERO)
        );
        let far = retry_after("Fri, 01 Jan 2100 00:00:00 GMT").expect("a date");
        assert!(far > Duration::from_secs(86_400 * 365));
        assert_eq!(
            [retry_after(""), retry_after("-1"), retry_after("soon")],
            [None; 3]
        );
    }

    #[test]
    fn given_locations_it_resolves_them_as_go() {
        let at = |l: &str| {
            Url::parse("http://h/a/b?q")
                .and_then(|u| u.join(l))
                .map(|u| u.to_string())
        };
        assert_eq!(at("c"), Ok("http://h/a/c".into()));
        assert_eq!(at("../c?x"), Ok("http://h/c?x".into()));
        assert_eq!(at("/c d"), Ok("http://h/c%20d".into()));
        assert_eq!(at("?z"), Ok("http://h/a/b?z".into()));
        assert_eq!(at("//g/x"), Ok("http://g/x".into()));
        assert_eq!(at("https://g"), Ok("https://g".into()));
    }
}
