//! The YouTrack REST client: authentication, retries, redirects, proxies and errors over ureq,
//! with the rules of Go's net/http.

use std::fmt::{self, Debug};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use idna::uts46::{AsciiDenyList, DnsLength, Hyphens, Uts46};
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
    /// How long a request may take with its retries: none is made that might not end in time.
    pub budget: Option<Duration>,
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
pub struct NetError {
    pub msg: String,
    timeout: bool,
    transient: bool,
}

/// What ureq hides from its callers: the request target to send and the status line received.
#[derive(Default)]
pub struct Wire {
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
            Some(ureq::Error::Io(e)) if e.to_string() == "invalid gzip header" => {
                Err("gzip: invalid header".into())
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

/// A URL as Go's net/url reads it.
#[derive(Clone, Default)]
pub struct Url {
    /// In lower case; empty for a relative reference.
    pub scheme: String,
    /// With its port, if it names one.
    pub host: String,
    /// The path as it is sent, still escaped.
    pub path: String,
    pub query: Option<String>,
    fragment: String,
    /// Name and password, unescaped.
    user: Option<(String, Option<String>)>,
    /// What follows the scheme when that is not a path: http:other.
    opaque: String,
    /// A scheme with a path but no host: http:/path.
    no_host: bool,
}

type Parsed<T> = std::result::Result<T, String>;

impl Url {
    pub fn parse(s: &str) -> Parsed<Url> {
        let start = s.split('#').next().unwrap_or_default();
        Url::read(s).map_err(|why| {
            let whole = why.starts_with("fragment: ");
            let why = why.trim_start_matches("fragment: ");
            format!("parse {}: {why}", quoted(if whole { s } else { start }))
        })
    }

    /// `parse` without the URL in its error.
    fn read(s: &str) -> Parsed<Url> {
        let (s, fragment) = s.split_once('#').unwrap_or((s, ""));
        if s.bytes().any(|c| c.is_ascii_control()) {
            return Err("net/url: invalid control character in URL".into());
        }
        let end = s.find(|c: char| !(c.is_ascii_alphanumeric() || "+-.".contains(c)));
        let (scheme, rest) = match end.filter(|i| s.as_bytes()[*i] == b':') {
            Some(0) => return Err("missing protocol scheme".into()),
            Some(i) if s.as_bytes()[0].is_ascii_alphabetic() => (&s[..i], &s[i + 1..]),
            _ => ("", s),
        };
        let (rest, query) = match rest.split_once('?') {
            Some((rest, q)) => (rest, Some(q.to_string())),
            None => (rest, None),
        };
        let mut url = Url {
            scheme: scheme.to_ascii_lowercase(),
            query,
            ..Url::default()
        };
        let mut path = rest;
        if !rest.starts_with('/') {
            if !scheme.is_empty() {
                url.opaque = rest.into();
                return Ok(url);
            }
            if rest.split('/').next().is_some_and(|s| s.contains(':')) {
                return Err("first path segment in URL cannot contain colon".into());
            }
        } else if let Some(after) = rest.strip_prefix("//")
            && (!scheme.is_empty() || !after.starts_with('/'))
        {
            let end = after.find('/').unwrap_or(after.len());
            path = &after[end..];
            let (user, host) = match after[..end].rsplit_once('@') {
                Some((user, host)) => (Some(user), host),
                None => (None, &after[..end]),
            };
            url.host = read_host(&url.scheme, host)?;
            url.user = user.map(read_user).transpose()?;
        } else {
            url.no_host = !scheme.is_empty();
        }
        check_escapes(path)?;
        url.path = escape_path(path, "");
        check_escapes(fragment).map_err(|e| format!("fragment: {e}"))?;
        url.fragment = escape_path(fragment, "?");
        Ok(url)
    }

    /// A Location header against this URL, as Go's ResolveReference.
    fn join(&self, location: &str) -> Parsed<Url> {
        let mut to = Url::parse(location)?;
        let absolute = !to.scheme.is_empty();
        if !absolute {
            to.scheme.clone_from(&self.scheme);
        }
        if absolute || !to.host.is_empty() || to.user.is_some() {
            to.path = escape_path(&resolve_dots(&to.path), "");
            return Ok(to);
        }
        if to.path.is_empty() && to.query.is_none() {
            to.query.clone_from(&self.query);
            if to.fragment.is_empty() {
                to.fragment.clone_from(&self.fragment);
            }
        }
        to.host.clone_from(&self.host);
        to.user.clone_from(&self.user);
        let whole = if to.path.is_empty() {
            self.path.clone()
        } else if to.path.starts_with('/') {
            to.path
        } else {
            let folder = self.path.rfind('/').map_or(0, |i| i + 1);
            format!("{}{}", &self.path[..folder], to.path)
        };
        to.path = escape_path(&resolve_dots(&whole), "");
        Ok(to)
    }

    /// The host without its port and brackets, and the port, which may be empty.
    fn host_and_port(&self) -> (&str, &str) {
        let (host, port) = match self.host.rfind(':') {
            Some(i) if self.host[i + 1..].bytes().all(|b| b.is_ascii_digit()) => {
                (&self.host[..i], &self.host[i + 1..])
            }
            _ => (self.host.as_str(), ""),
        };
        let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
        (bare.unwrap_or(host), port)
    }

    fn text(&self, query: bool, login: &str) -> String {
        let mut out = String::new();
        if !self.scheme.is_empty() {
            out = format!("{}:", self.scheme);
        }
        if !self.opaque.is_empty() {
            out += &self.opaque;
        } else {
            let bare = self.host.is_empty() && login.is_empty();
            if !(self.no_host && bare) && !(bare && self.path.is_empty()) {
                out = format!("{out}//{login}{}", self.host);
            }
            out += &self.path;
        }
        if let Some(q) = self.query.as_ref().filter(|_| query) {
            out = format!("{out}?{q}");
        }
        if !self.fragment.is_empty() {
            out = format!("{out}#{}", self.fragment);
        }
        out
    }

    /// Without the query and with the password hidden.
    fn redacted(&self) -> String {
        let login = self
            .user
            .as_ref()
            .map_or(String::new(), |(name, password)| {
                let hidden = if password.is_some() { ":xxxxx" } else { "" };
                let mut out = String::new();
                for b in name.bytes() {
                    let plain = b.is_ascii_alphanumeric() || b"-_.~$&+,;=".contains(&b);
                    push_escaped(&mut out, b, plain);
                }
                format!("{out}{hidden}@")
            });
        self.text(false, &login)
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

/// Go's error for the first "%" that no two hex digits follow.
fn check_escapes(s: &str) -> Parsed<()> {
    let bytes = s.as_bytes();
    for (i, _) in s.match_indices('%') {
        let hex = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_hexdigit);
        if !(hex(i + 1) && hex(i + 2)) {
            let bad = String::from_utf8_lossy(&bytes[i..bytes.len().min(i + 3)]);
            return Err(format!("invalid URL escape {}", quoted(&bad)));
        }
    }
    Ok(())
}

fn read_user(s: &str) -> Parsed<(String, Option<String>)> {
    let known = |c: char| c.is_ascii_alphanumeric() || "-._:~!$&'()*+,;=%@".contains(c);
    if !s.chars().all(known) {
        return Err("net/url: invalid userinfo".into());
    }
    check_escapes(s)?;
    Ok(match s.split_once(':') {
        Some((name, password)) => (unescape(name), Some(unescape(password))),
        None => (unescape(s), None),
    })
}

fn read_host(scheme: &str, host: &str) -> Parsed<String> {
    let port = |p: &str| match p.strip_prefix(':') {
        _ if p.is_empty() => Ok(()),
        Some(digits) if digits.bytes().all(|b| b.is_ascii_digit()) => Ok(()),
        _ => Err(format!("invalid port {} after host", quoted(p))),
    };
    match host.rfind('[') {
        Some(0) => {
            let end = host.rfind(']').ok_or("missing ']' in host")?;
            port(&host[end + 1..])?;
            let name = host_text(&host[1..end])?;
            match name.split('%').next().unwrap_or_default().parse::<IpAddr>() {
                Ok(IpAddr::V6(_)) => return Ok(format!("[{name}]{}", &host[end + 1..])),
                Ok(IpAddr::V4(_)) => return Err("invalid IP-literal".into()),
                Err(_) => {
                    return Err(format!(
                        "invalid host: ParseAddr({}): unable to parse IP",
                        quoted(&name)
                    ));
                }
            }
        }
        Some(_) => return Err("invalid IP-literal".into()),
        None => {}
    }
    let colon = if matches!(scheme, "http" | "https") {
        host.find(':')
    } else {
        host.rfind(':')
    };
    if let Some(i) = colon {
        port(&host[i..])?;
    }
    host_text(host)
}

/// A host name unescaped. Only bytes past ASCII, and "%" itself, may be escaped there.
fn host_text(host: &str) -> Parsed<String> {
    check_escapes(host)?;
    let b = host.as_bytes();
    if let Some((i, _)) = host
        .match_indices('%')
        .find(|(i, _)| b[i + 1] < b'8' && &host[*i..i + 3] != "%25")
    {
        return Err(format!("invalid URL escape {}", quoted(&host[i..i + 3])));
    }
    let known = |c: char| {
        !c.is_ascii() || c.is_ascii_alphanumeric() || "-_.~!$&'()*+,;=:[]<>\"%".contains(c)
    };
    if let Some(c) = host.chars().find(|c| !known(*c)) {
        let c = quoted(&c.to_string());
        return Err(format!("invalid character {c} in host name"));
    }
    Ok(unescape(host))
}

impl fmt::Display for Url {
    /// Without the user name and password.
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.text(true, ""))
    }
}

/// Escapes a path as Go sends it: unchanged when every byte is allowed, else wholly re-escaped.
/// `also` has more bytes to allow.
fn escape_path(path: &str, also: &str) -> String {
    let also = also.as_bytes();
    let plain =
        |b: u8| b.is_ascii_alphanumeric() || b"-_.~$&+,/:;=@".contains(&b) || also.contains(&b);
    if path.bytes().all(|b| plain(b) || b"!'()*[]%".contains(&b)) {
        return path.into();
    }
    let raw = path.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            // Checked by check_escapes: two hex digits follow.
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

/// Resolves "." and ".." segments, as Go's resolvePath.
fn resolve_dots(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let mut out = String::from("/");
    let mut first = true;
    for segment in path.split('/') {
        match segment {
            "." => first = false,
            ".." => {
                out.truncate(out[1..].rfind('/').map_or(1, |i| i + 1));
                first = out.len() == 1;
            }
            s => {
                if !first {
                    out.push('/');
                }
                out += s;
                first = false;
            }
        }
    }
    if matches!(path.rsplit('/').next(), Some("." | "..")) {
        out.push('/');
    }
    // One "/" was there from the start.
    if out.starts_with("//") {
        out.remove(0);
    }
    out
}

/// Whether a server could read a segment of an unescaped path as "." or "..". Some take "\\" for "/",
/// and Java servers drop what follows a ";".
fn has_dots(path: &[u8]) -> bool {
    path.split(|b| matches!(b, b'/' | b'\\')).any(|s| {
        let name = s.split(|b| *b == b';').next();
        matches!(name, Some(b"." | b".."))
    })
}

/// Connections with Go's proxy, dialing and TLS rules. Redirects are the caller's to follow.
pub fn connections(user_agent: &str, timeout: Duration, wire: Arc<Mutex<Wire>>) -> Agent {
    let config = Agent::config_builder()
        .http_status_as_error(false)
        .allow_non_standard_methods(true)
        .timeout_global(Some(timeout))
        .max_response_header_size(HEAD_LIMIT)
        // Redirects and proxies follow Go's rules here, not ureq's.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .proxy(None)
        .user_agent(user_agent)
        .tls_config(
            TlsConfig::builder()
                .root_certs(root_certs())
                .unversioned_rustls_crypto_provider(tls_provider())
                .build(),
        )
        .build();
    let connector = Dial.chain(Tls::default()).chain(Tap(wire));
    Agent::with_parts(config, connector, NoResolver)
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
        let wire = Arc::new(Mutex::new(Wire::default()));
        Client {
            agent: connections(agent, timeout, wire.clone()),
            wire,
            base: base.into(),
            token,
            user_agent: agent.into(),
            timeout,
            budget: None,
            debug,
            from,
        }
    }

    /// Whether `u` is under the service URL, the only place the token is sent to. When that has a
    /// path, one with dot segments left is not: the server could resolve them to a place outside.
    fn in_scope(&self, u: &Url) -> bool {
        let Ok(base) = Url::parse(&self.base) else {
            return false;
        };
        if u.scheme != base.scheme || !u.host.eq_ignore_ascii_case(&base.host) {
            return false;
        }
        let (path, prefix) = (unescaped(&u.path), unescaped(&base.path));
        let end = prefix.iter().rposition(|b| *b != b'/').map_or(0, |i| i + 1);
        let Some(rest) = path.strip_prefix(&prefix[..end]) else {
            return false;
        };
        end == 0 || ((rest.is_empty() || rest[0] == b'/') && !has_dots(&path))
    }

    /// One request and one response, without redirects.
    fn round_trip(
        &self,
        method: &str,
        url: &Url,
        headers: &Headers,
        body: Option<Payload>,
        sink: Option<&mut Sink>,
        left: Option<Duration>,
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
        let result = self.exchange(method, url, sent, authorized, body, sink, left);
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
        left: Option<Duration>,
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
                // Bytes, because a string may only be ASCII there.
                req = req.header(name, value.as_bytes());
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
        if left.is_some_and(|l| l.is_zero()) {
            return Err(ureq::Error::Timeout(ureq::Timeout::Global).into());
        }
        let result = match body {
            Some(Payload::Bytes(bytes)) => self.run(req.body(bytes).map_err(built)?, left),
            Some(Payload::Upload(upload)) => {
                let mut reader = (upload.open)().map_err(ureq::Error::Io)?;
                let req = req.header("Content-Length", upload.length);
                let body = ureq::SendBody::from_reader(&mut *reader);
                self.run(req.body(body).map_err(built)?, left)
            }
            // A download may take as long as it needs: only the wait for the answer and each
            // pause in it are limited.
            None if sink.is_some() => {
                let req = req.body(()).map_err(built)?;
                let limit = Some(self.timeout);
                let wait = left.or(limit);
                let config = self.agent.configure_request(req).timeout_global(None);
                let config = config.timeout_connect(wait).timeout_recv_response(wait);
                self.agent.run(config.timeout_per_read(limit).build())
            }
            None => self.run(req.body(()).map_err(built)?, left),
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

    /// `left` replaces the client's timeout.
    fn run<S: ureq::AsSendBody>(
        &self,
        req: http::Request<S>,
        left: Option<Duration>,
    ) -> std::result::Result<http::Response<ureq::Body>, ureq::Error> {
        // Not for a first request: ureq then builds the TLS configuration again.
        if left.is_none() {
            return self.agent.run(req);
        }
        let config = self.agent.configure_request(req).timeout_global(left);
        self.agent.run(config.build())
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
        for (name, value) in headers {
            if name.is_empty() || !name.chars().all(token_char) {
                let why = format!("net/http: invalid header field name {}", quoted(name));
                return Err(refuse(&url.to_string(), why));
            }
            if value.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
                let name = quoted(name);
                let why = format!("net/http: invalid header field value for {name}");
                return Err(refuse(&url.to_string(), why));
            }
        }
        if !self.token.is_empty() && !self.in_scope(&url) && has_dots(&unescaped(&url.path)) {
            let why = format!(
                "refusing a path with \".\" or \"..\", which may lead outside {}",
                self.base
            );
            return Err(refuse(&url.to_string(), why));
        }
        let own_referer = headers.iter().any(|(n, _)| n == "Referer");
        let (mut hop, mut headers, mut body) = (method.to_string(), headers.clone(), body);
        let mut hops = 0;
        let started = Instant::now();
        loop {
            // The timeout is for the request with all its redirects.
            let left = (hops > 0).then(|| self.timeout.saturating_sub(started.elapsed()));
            let resp = self
                .round_trip(&hop, &url, &headers, body, sink.as_deref_mut(), left)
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
            } else if next.user.is_some() {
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
        let started = Instant::now();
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
            let late = |budget| started.elapsed().saturating_add(wait + self.timeout) > budget;
            if why.is_empty() || self.budget.is_some_and(late) {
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
        if method == "DELETE" {
            // Done, however the answer ends.
            return Ok(r.received);
        }
        self.whole(r, method, path)
    }

    /// The body of an answer, or a Fault that says how reading it failed.
    pub fn whole(&self, r: Response, method: &str, path: &str) -> Result<Vec<u8>> {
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
        if url.user.is_some() {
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

/// Go's limit for the head of a response.
const HEAD_LIMIT: usize = 10 << 20;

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
    // Sun, 06 Nov 1994 08:49:37 GMT, Sunday, 06-Nov-94 08:49:37 GMT or Sun Nov  6 08:49:37 1994.
    let words: Vec<&str> = h.split([' ', ':']).filter(|w| !w.is_empty()).collect();
    let (day, month, year, time) = match words[..] {
        [_, day, month, year, h, m, s, "GMT"] if year.len() == 4 => (day, month, year, [h, m, s]),
        [_, date, h, m, s, _] => {
            let [day, month, year] = date.split('-').collect::<Vec<_>>()[..] else {
                return None;
            };
            (day, month, year, [h, m, s])
        }
        [_, month, day, h, m, s, year] if year.len() == 4 => (day, month, year, [h, m, s]),
        _ => return None,
    };
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let month = MONTHS.find(month).filter(|i| i % 3 == 0)? as i64 / 3 + 1;
    let n = |s: &str| s.parse::<i64>().ok().filter(|_| s.len() <= 4);
    let mut year = n(year)?;
    if year < 100 {
        year += if year < 69 { 2000 } else { 1900 };
    }
    // Howard Hinnant's civil-to-days algorithm.
    let y = year - i64::from(month <= 2);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + n(day)? - 1;
    let days = y.div_euclid(400) * 146_097 + y.rem_euclid(400) * 365 + y.rem_euclid(400) / 4
        - y.rem_euclid(400) / 100
        + doy
        - 719_468;
    let at = days * 86_400 + n(time[0])? * 3600 + n(time[1])? * 60 + n(time[2])?;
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
            ureq::Error::LargeResponseHeader(..) => error(
                format!(
                    "net/http: HTTP/1.x transport connection broken: net/http: server response headers exceeded {HEAD_LIMIT} bytes; aborted"
                ),
                false,
            ),
            e => error(e.to_string(), false),
        }
    }
}

/// Go's words for a failed handshake.
fn tls_message(e: &rustls::Error) -> String {
    // Go looks for "HTTP/" in the answer, which rustls does not pass on. In practice nothing else
    // answers a handshake with something that is not TLS.
    if let rustls::Error::InvalidMessage(rustls::InvalidMessage::InvalidContentType) = e {
        return "http: server gave HTTP response to HTTPS client".into();
    }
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
        CertificateError::Other(e) if e.to_string() == "UnsupportedCriticalExtension" => {
            "unhandled critical extension".into()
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
    /// As written, or the scheme's own; empty when that is unknown.
    port: String,
    /// User name and password.
    user: Option<(String, String)>,
}

impl Proxy {
    /// Reads a value such as http://user:pw@proxy:3128 or proxy:3128. Go connects directly when
    /// it cannot read one; here that is an error, whose text does not show the password.
    fn parse(s: &str) -> std::result::Result<Proxy, String> {
        let url = Url::read(s)
            .and_then(|u| match u.scheme.is_empty() || u.host.is_empty() {
                true => Url::read(&format!("http://{s}")).or(Ok(u)),
                false => Ok(u),
            })
            .or_else(|e| Url::read(&format!("http://{s}")).map_err(|_| e))
            .map_err(|e| format!("invalid proxy address: {e}"))?;
        let (host, port) = url.host_and_port();
        let port = match url.scheme.as_str() {
            _ if !port.is_empty() => port,
            "http" => "80",
            "https" => "443",
            "socks5" | "socks5h" => "1080",
            _ => "",
        };
        Ok(Proxy {
            host: host.into(),
            port: port.into(),
            user: url.user.map(|(name, pw)| (name, pw.unwrap_or_default())),
            scheme: url.scheme,
        })
    }

    /// Whether it speaks SOCKS5. Like Go, any other scheme is taken for an HTTP proxy.
    fn is_socks(&self) -> bool {
        matches!(self.scheme.as_str(), "socks5" | "socks5h")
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
        if scheme == "http" && !env("REQUEST_METHOD").is_empty() {
            return Err("refusing to use HTTP_PROXY value in CGI environment; see golang.org/s/cgihttpproxy".into());
        }
        if skips_proxy(&either("NO_PROXY", "no_proxy"), host, port) {
            return Ok(None);
        }
        Proxy::parse(&given).map(Some)
    }

    fn credentials(&self) -> Option<String> {
        let (name, password) = self.user.as_ref()?;
        let login = BASE64_STANDARD.encode(format!("{name}:{password}"));
        Some(format!("Basic {login}"))
    }
}

pub fn unescape(s: &str) -> String {
    String::from_utf8_lossy(&unescaped(s)).into_owned()
}

fn unescaped(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let code = (b[i] == b'%')
            .then(|| b.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    out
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

/// Whether a request to host:port goes direct: loopback always does, then NO_PROXY's entries. The
/// rules are those of golang.org/x/net/http/httpproxy.
fn skips_proxy(no_proxy: &str, host: &str, port: u16) -> bool {
    let ip: Option<IpAddr> = host.split('%').next().and_then(|h| h.parse().ok());
    let ip = ip.map(|ip| ip.to_canonical());
    if host == "localhost" || ip.is_some_and(|ip| ip.is_loopback()) {
        return true;
    }
    let host = punycode(&host.to_lowercase());
    let port = port.to_string();
    for entry in no_proxy.split(',') {
        let entry = entry.trim().to_lowercase();
        if entry == "*" {
            return true;
        }
        if let Some((net, bits)) = entry.split_once('/')
            && let (Ok(net), Ok(bits)) = (net.parse::<IpAddr>(), bits.parse::<u32>())
            && bits <= if net.is_ipv4() { 32 } else { 128 }
        {
            if ip.is_some_and(|ip| in_network(ip, net, bits)) {
                return true;
            }
            continue;
        }
        let (name, only) = split_entry(&entry).unwrap_or((&entry, ""));
        let here = only.is_empty() || only == port;
        if let Ok(own) = name.parse::<IpAddr>() {
            if here && ip == Some(own.to_canonical()) {
                return true;
            }
            continue;
        }
        if name.is_empty() || !here || ip.is_some() {
            continue;
        }
        let name = name
            .strip_prefix('*')
            .filter(|n| n.starts_with('.'))
            .unwrap_or(name);
        let below = punycode(&if name.starts_with('.') {
            name.to_string()
        } else {
            format!(".{name}")
        });
        if host.ends_with(&below) || (!name.starts_with('.') && host == below[1..]) {
            return true;
        }
    }
    false
}

/// Host and port of an entry such as name:80 or [::1]:80; None when it has no port.
fn split_entry(entry: &str) -> Option<(&str, &str)> {
    let (host, port) = entry.rsplit_once(':')?;
    let bare = match host.strip_prefix('[') {
        Some(h) => h.strip_suffix(']')?,
        None => host,
    };
    let brackets = ['[', ']'];
    let plain = host.starts_with('[') || !host.contains(':');
    (plain && !bare.contains(brackets) && !port.contains(brackets)).then_some((bare, port))
}

fn punycode(name: &str) -> String {
    if name.is_ascii() {
        return name.into();
    }
    let deny = AsciiDenyList::STD3;
    match Uts46::new().to_ascii(name.as_bytes(), deny, Hyphens::Check, DnsLength::Ignore) {
        Ok(name) => name.into_owned(),
        Err(_) => name.into(),
    }
}

/// `ip` is canonical. As in Go, an IPv4 address is only in an IPv6 network that keeps the prefix of
/// the mapped addresses, ::ffff:0:0/96.
fn in_network(ip: IpAddr, net: IpAddr, bits: u32) -> bool {
    let shifted = |v: u128, width: u32| v.checked_shr(width - bits).unwrap_or(0);
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            shifted(u32::from(a).into(), 32) == shifted(u32::from(b).into(), 32)
        }
        (IpAddr::V4(a), IpAddr::V6(b)) if bits >= 96 && b.to_ipv4_mapped().is_some() => {
            shifted(a.to_ipv6_mapped().into(), 128) == shifted(b.into(), 128)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => shifted(a.into(), 128) == shifted(b.into(), 128),
        _ => false,
    }
}

fn host_port(host: &str, port: impl fmt::Display) -> String {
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
        // Go dials this machine then, and names no address in its errors.
        Err(_) if host.is_empty() => vec![SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)],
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
    let shown = |a: &SocketAddr| {
        if host.is_empty() {
            format!(":{port}")
        } else {
            a.to_string()
        }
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
                "dial tcp {}: {}: {}",
                shown(&a),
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
        Some((a, _)) => late(&shown(&a)),
        None => late(&shown(&first)),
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
        let socks = proxy.is_socks();
        let link = match proxy.port.parse() {
            Ok(port) => open(&proxy.host, port),
            Err(_) if proxy.port.is_empty() => open(&proxy.host, 0),
            Err(_) => Err(DialError {
                msg: format!("dial tcp: address {}: invalid port", proxy.port),
                timeout: false,
                transient: true,
            }),
        };
        let stream = link.map_err(|e| {
            let msg = if socks {
                format!(
                    "socks connect tcp {}->{}: {}",
                    host_port(&proxy.host, &proxy.port),
                    host_port(&host, port),
                    e.msg
                )
            } else {
                format!("proxyconnect tcp: {}", e.msg)
            };
            DialError {
                msg,
                transient: e.transient && !e.timeout,
                ..e
            }
            .into_ureq()
        })?;
        if socks {
            let stream = socks_connect(stream, &proxy, &host, port, limit).map_err(|e| {
                DialError::fixed(format!(
                    "socks connect tcp {}->{}: {e}",
                    host_port(&proxy.host, &proxy.port),
                    host_port(&host, port)
                ))
            })?;
            return Ok(Some(Box::new(Tcp::new(stream, details.config))));
        }
        let mut link: Box<dyn Transport> = Box::new(Tcp::new(stream, details.config));
        if proxy.scheme == "https" {
            let uri: http::Uri = format!("https://{}/", host_port(&proxy.host, &proxy.port))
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
/// Go accepts a server certificate that is a CA itself when the system trusts it or its issuer, which
/// is common on self-hosted servers. rustls's checks refuse any CA used that way, so where ytrack
/// uses them the connection is made again with OwnCertificate.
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

/// Accepts a certificate that is a CA itself, which rustls's own checks never do for a server: one
/// that is in the system's trust store, or that a CA in the store signed directly. It must be valid
/// now and for the server's name, and be allowed to identify a server.
#[derive(Debug)]
struct OwnCertificate {
    trusted: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
}

impl OwnCertificate {
    /// Whether `by`, a trusted certificate, is a CA that signed `own`. A CA with name constraints is
    /// refused, because they are not checked here, and so is another certificate of the server's own
    /// name and key, which Go does not take for an issuer either.
    fn signed(&self, by: &CertificateDer, own: &Certificate, now: UnixTime) -> bool {
        let Some(ca) = read_certificate(by).filter(|ca| ca.subject == own.issuer) else {
            return false;
        };
        ca.key != own.key
            && ca.is_ca
            && ca.may_sign
            && ca.for_servers
            && !ca.constrained
            && ca.from <= now
            && now <= ca.to
            // Refuses critical extensions that nothing here knows.
            && ParsedCertificate::try_from(by).is_ok()
            && self
                .provider
                .signature_verification_algorithms
                .all
                .iter()
                .any(|a| {
                    a.signature_alg_id().as_ref() == own.algorithm
                        && a.public_key_alg_id().as_ref() == ca.key_algorithm
                        && a.verify_signature(ca.key, own.signed, own.signature).is_ok()
                })
    }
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
        let parsed = ParsedCertificate::try_from(own)?;
        let read = read_certificate(own).ok_or(CertificateError::BadEncoding)?;
        if now < read.from {
            return Err(CertificateError::NotValidYetContext {
                time: now,
                not_before: read.from,
            }
            .into());
        }
        if now > read.to {
            return Err(CertificateError::ExpiredContext {
                time: now,
                not_after: read.to,
            }
            .into());
        }
        verify_server_name(&parsed, name)?;
        let known = |t: &CertificateDer| t == own || self.signed(t, &read, now);
        if !self.trusted.iter().any(known) {
            return Err(CertificateError::UnknownIssuer.into());
        }
        if !read.for_servers {
            return Err(CertificateError::InvalidPurpose.into());
        }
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

/// What OwnCertificate needs of a certificate, as slices of its DER.
struct Certificate<'a> {
    /// The part that is signed.
    signed: &'a [u8],
    algorithm: &'a [u8],
    signature: &'a [u8],
    issuer: &'a [u8],
    subject: &'a [u8],
    key_algorithm: &'a [u8],
    key: &'a [u8],
    from: UnixTime,
    to: UnixTime,
    is_ca: bool,
    /// Its key usage, if it has one, includes signing certificates.
    may_sign: bool,
    /// Its extended key usage, if it has one, includes TLS servers.
    for_servers: bool,
    /// It limits the names below it.
    constrained: bool,
}

fn read_certificate(cert: &[u8]) -> Option<Certificate<'_>> {
    let bits = |b| match der(b)? {
        // A bit string starts with how many bits of its last byte are unused.
        (0x03, [0, bits @ ..], after) => Some((bits, after)),
        _ => None,
    };
    let (_, whole, _) = der(cert)?;
    let (_, mut rest, after) = der(whole)?;
    let signed = &whole[..whole.len() - after.len()];
    let (_, algorithm, after) = der(after)?;
    let (signature, _) = bits(after)?;
    // An optional version, then the serial number.
    if rest.first() == Some(&0xA0) {
        rest = der(rest)?.2;
    }
    rest = der(rest)?.2;
    let (_, same, rest) = der(rest)?;
    let (_, issuer, rest) = der(rest)?;
    let (_, validity, rest) = der(rest)?;
    let (_, subject, rest) = der(rest)?;
    let (_, public_key, mut rest) = der(rest)?;
    let (_, key_algorithm, after) = der(public_key)?;
    let (key, _) = bits(after)?;
    if same != algorithm {
        return None;
    }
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
    let mut out = Certificate {
        signed,
        algorithm,
        signature,
        issuer,
        subject,
        key_algorithm,
        key,
        from: time(validity)?,
        to: time(der(validity)?.2)?,
        is_ca: false,
        may_sign: true,
        for_servers: true,
        constrained: false,
    };
    while !rest.is_empty() {
        let (tag, content, next) = der(rest)?;
        rest = next;
        if tag != 0xA3 {
            continue;
        }
        let mut extensions = der(content)?.1;
        while !extensions.is_empty() {
            let (_, extension, next) = der(extensions)?;
            extensions = next;
            let (_, id, value) = der(extension)?;
            // Past the optional "critical", an octet string.
            let (tag, mut value, after) = der(value)?;
            if tag == 0x01 {
                value = der(after)?.1;
            }
            match id {
                // Basic constraints: { ca BOOLEAN, ... }
                [0x55, 0x1D, 0x13] => {
                    out.is_ca = matches!(der(value)?.1, [0x01, 0x01, 0xFF, ..]);
                }
                // Key usage: a bit string whose sixth bit is for signing certificates.
                [0x55, 0x1D, 0x0F] => {
                    out.may_sign = der(value)?.1.get(1).is_some_and(|b| b & 0x04 != 0);
                }
                // Extended key usage: a list of purposes.
                [0x55, 0x1D, 0x25] => {
                    let mut purposes = der(value)?.1;
                    out.for_servers = false;
                    while !purposes.is_empty() {
                        let (_, purpose, next) = der(purposes)?;
                        purposes = next;
                        let server = [0x2B, 6, 1, 5, 5, 7, 3, 1];
                        out.for_servers |= purpose == server || purpose == [0x55, 0x1D, 0x25, 0];
                    }
                }
                // Name constraints.
                [0x55, 0x1D, 0x1E] => out.constrained = true,
                _ => {}
            }
        }
    }
    Some(out)
}

/// Whether certificates are read from files: everywhere but on Windows and Apple's systems, and
/// there when $SSL_CERT_FILE or $SSL_CERT_DIR is set, which then replace the system's.
fn roots_in_files() -> bool {
    !cfg!(any(windows, target_vendor = "apple")) || roots_named()
}

/// The certificates trusted from files, in the places Go looks in. As there, $SSL_CERT_FILE replaces
/// only the system's file, and $SSL_CERT_DIR only its directories.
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
    certificates_in(&env("SSL_CERT_FILE"), &env("SSL_CERT_DIR"), files, dirs)
}

/// The certificates of the first of `files` and all `dirs`, or of those named instead.
fn certificates_in(
    file: &str,
    dir: &str,
    files: &[&str],
    dirs: &[&str],
) -> Vec<CertificateDer<'static>> {
    let file = if file.is_empty() {
        files.iter().map(PathBuf::from).find(|f| f.exists())
    } else {
        Some(file.into())
    };
    let dirs: Vec<PathBuf> = if dir.is_empty() {
        dirs.iter().map(PathBuf::from).collect()
    } else {
        std::env::split_paths(dir).collect()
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

/// Whether the user names certificates by hand.
fn roots_named() -> bool {
    !env("SSL_CERT_FILE").is_empty() || !env("SSL_CERT_DIR").is_empty()
}

/// What decides whether a server is trusted: the system, unless certificates are named by hand.
/// The platform verifier is not used for those, because it would read only the named place.
fn root_certs() -> RootCerts {
    if !roots_named() {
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
            let (name, password) = user;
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
                .filter(|p| !p.is_socks());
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
        if self.inner.buffers().input_append_buf().is_empty() {
            // The head of the response is larger than the buffer; this makes it grow.
            self.inner.buffers().tmp_and_output();
        }
        let more = match (self.inner.await_input(t), self.unsent.take()) {
            (Ok(true), unsent) => {
                self.unsent = unsent;
                true
            }
            (_, Some(e)) if self.fresh => return Err(e.into()),
            (done, _) => done?,
        };
        let mut input = self.inner.buffers().input();
        let find = |b: &[u8], what: &[u8]| b.windows(what.len()).position(|w| w == what);
        while self.fresh
            && let Some(end) = find(input, b"\r\n")
        {
            let line = String::from_utf8_lossy(&input[..end]).into_owned();
            // An interim response, such as 100 Continue, comes before the real one.
            let code = line.split(' ').nth(1).unwrap_or_default();
            if code.starts_with('1') && code != "101" {
                let Some(end) = find(input, b"\r\n\r\n") else {
                    break;
                };
                input = &input[end + 4..];
                continue;
            }
            self.fresh = false;
            let mut wire = self.wire.lock().unwrap_or_else(PoisonError::into_inner);
            wire.status_line = line;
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

    #[test]
    fn given_dot_segments_it_resolves_them_in_every_kind_of_location() {
        let at = |l: &str| {
            Url::parse("http://h/yt/api/x")
                .and_then(|u| u.join(l))
                .map(|u| u.to_string())
        };
        for l in [
            "http://h/yt/../s",
            "//h/yt/../s",
            "/yt/../s",
            "../../s",
            "/a/../../s",
        ] {
            assert_eq!(at(l), Ok("http://h/s".into()), "{l}");
        }
        assert_eq!(at("http://g/a/./b/.."), Ok("http://g/a/".into()));
        assert_eq!(at("http:x"), Ok("http:x".into()));
        assert_eq!(at("#f"), Ok("http://h/yt/api/x#f".into()));
        let why = |l: &str| at(l).expect_err("not a URL");
        assert_eq!(
            why("http://[::1"),
            r#"parse "http://[::1": missing ']' in host"#
        );
        assert!(why("http://h:1x/").ends_with(r#"invalid port ":1x" after host"#));
        assert!(why("http://a\\@h/").ends_with("net/url: invalid userinfo"));
    }

    #[test]
    fn given_a_service_path_the_token_stays_below_it() {
        let scoped = |base: &str, url: &str| {
            let timeout = Duration::from_secs(1);
            let client = Client::new(base, "t".into(), "", timeout, false, String::new());
            Url::parse(url).is_ok_and(|u| client.in_scope(&u))
        };
        let yt = "https://h/yt";
        for good in [
            "https://h/yt",
            "https://H/yt/x",
            "https://h/%79t/a..b/...",
            "https://h/yt/x?a=../..",
        ] {
            assert!(scoped(yt, good), "{good}");
        }
        for bad in [
            "http://h/yt/x",
            "https://g/yt/x",
            "https://h:444/yt/x",
            "https://h/ytx",
            "https://h/",
            "https://h/yt/../x",
            "https://h/yt/%2e%2E/x",
            "https://h/yt/.%2e",
            "https://h/yt/a%2f..%2f..%2fx",
            "https://h/yt/a\\..\\..\\x",
            "https://h/yt/..;a=b/x",
            "https://h/yt/./x",
        ] {
            assert!(!scoped(yt, bad), "{bad}");
        }
        // Nothing of the host is outside then.
        assert!(scoped("https://h", "https://h/a/../b"));
    }

    #[test]
    fn given_no_proxy_edge_cases_it_follows_httpproxy() {
        let direct = |list: &str, host: &str| skips_proxy(list, host, 443);
        assert!(direct(".", "acme.com.") && !direct(".", "acme.com"));
        assert!(!direct("acme.com", "acme.com.") && direct("acme.com.", "acme.com."));
        assert!(!direct("", "localhost.") && direct("", "::ffff:127.0.0.1"));
        assert!(direct("bücher.de", "xn--bcher-kva.de") && direct("BÜCHER.de", "a.bücher.de"));
        assert!(direct("::ffff:10.0.0.0/104", "10.1.2.3") && !direct("::/0", "10.1.2.3"));
        assert!(direct("[fd00::1]:443", "fd00::1") && !direct("[fd00::1]", "fd00::1"));
        assert!(!direct("acme.com:0", "acme.com") && !direct("3", "10.1.2.3"));
        assert!(!direct("10.0.0.0/33", "10.0.0.0"));
    }

    #[test]
    fn given_a_proxy_value_it_reads_it_as_go() {
        let read = |s: &str| {
            Proxy::parse(s).map(|p| (p.scheme.clone(), format!("{}:{}", p.host, p.port), p.user))
        };
        let plain = |scheme: &str, at: &str| Ok((scheme.to_string(), at.to_string(), None));
        assert_eq!(read("proxy:3128"), plain("http", "proxy:3128"));
        assert_eq!(read("https://proxy"), plain("https", "proxy:443"));
        assert_eq!(read("socks4://proxy:9"), plain("socks4", "proxy:9"));
        assert_eq!(read("socks5h://[::1]"), plain("socks5h", "::1:1080"));
        let login = Some(("u:".to_string(), "p@".to_string()));
        assert_eq!(
            read("u%3A:p%40@h"),
            Ok(("http".into(), "h:80".into(), login))
        );
        assert_eq!(
            read("http://u:s3cret%@h"),
            Err("invalid proxy address: invalid URL escape \"%\"".into())
        );
    }

    #[test]
    fn given_only_one_ssl_variable_the_system_keeps_the_other_place() {
        const PEM: &str = "-----BEGIN CERTIFICATE-----\nMA==\n-----END CERTIFICATE-----\n";
        let root = std::env::temp_dir().join(format!("ytrack-roots-{}", std::process::id()));
        let (own, system) = (root.join("own"), root.join("system"));
        for (dir, text) in [(&own, "MQ=="), (&system, "MA==")] {
            std::fs::create_dir_all(dir.join("d")).expect("a folder");
            for name in ["f.pem", "d/x.pem"] {
                let text = PEM.replace("MA==", text);
                std::fs::write(dir.join(name), text).expect("a file");
            }
        }
        let at = |dir: &std::path::Path, name: &str| dir.join(name).display().to_string();
        let (file, dir) = (at(&system, "f.pem"), at(&system, "d"));
        let read = |own_file: &str, own_dir: &str| -> Vec<u8> {
            let found = certificates_in(own_file, own_dir, &["/nowhere", &file], &[&dir]);
            found.iter().map(|c| c[0]).collect()
        };
        assert_eq!(read("", ""), b"00");
        assert_eq!(read(&at(&own, "f.pem"), ""), b"10");
        assert_eq!(read("", &at(&own, "d")), b"01");
        assert_eq!(read(&at(&own, "f.pem"), &at(&own, "d")), b"11");
        std::fs::remove_dir_all(root).expect("removed");
    }

    #[test]
    fn given_dates_out_of_range_a_retry_after_is_ignored() {
        for h in [
            "Fri, 01 Jan 99999999999999999 00:00:00 GMT",
            "Fri, 99999999999999999 Jan 2030 00:00:00 GMT",
            "Fri, 01 Jan 2030 99999999999999999:00:00 GMT",
        ] {
            assert_eq!(retry_after(h), None, "{h}");
        }
        let far = Duration::from_secs(86_400 * 365);
        assert!(retry_after("Friday, 01-Jan-60 00:00:00 GMT").is_some_and(|d| d > far));
        assert!(retry_after("Fri Jan  1 00:00:00 2100").is_some_and(|d| d > far));
    }

    /// Certificates valid from 2020 to 2100, all with the first one's key as signer: the CA "root",
    /// a CA of another name, a "root" that is not a CA, and the server h.example, a CA too.
    const CERTIFICATES: &str = "\
-----BEGIN CERTIFICATE-----
MIIBUDCB96ADAgECAgEBMAoGCCqGSM49BAMCMA8xDTALBgNVBAMTBHJvb3QwIBcN
MjAwMTAxMDAwMDAwWhgPMjEwMDAxMDEwMDAwMDBaMA8xDTALBgNVBAMTBHJvb3Qw
WTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASn0CTqFY7wDvPzTMhAyCVwTZSS+w8t
E7UHY8zQnohhYZgqGEKfmTxUvQOqQEBJ76TV6wwbPiMnxkmJKGtM+8aZo0IwQDAO
BgNVHQ8BAf8EBAMCAgQwDwYDVR0TAQH/BAUwAwEB/zAdBgNVHQ4EFgQUAIUdUgJI
XiascPhmtv+rfHba2TYwCgYIKoZIzj0EAwIDSAAwRQIhAJ79M3tmHPeAp8ORlEAH
AwrjYevKkC94C5JeXJSS5eKNAiBOWOpTOfkErBAFWXAf3ByY200MEjA4+6KwZrJo
JvXv/w==
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
MIIBUDCB+KADAgECAgECMAoGCCqGSM49BAMCMA8xDTALBgNVBAMTBHJvb3QwIBcN
MjAwMTAxMDAwMDAwWhgPMjEwMDAxMDEwMDAwMDBaMBAxDjAMBgNVBAMTBW90aGVy
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEp9Ak6hWO8A7z80zIQMglcE2UkvsP
LRO1B2PM0J6IYWGYKhhCn5k8VL0DqkBASe+k1esMGz4jJ8ZJiShrTPvGmaNCMEAw
DgYDVR0PAQH/BAQDAgIEMA8GA1UdEwEB/wQFMAMBAf8wHQYDVR0OBBYEFACFHVIC
SF4mrHD4Zrb/q3x22tk2MAoGCCqGSM49BAMCA0cAMEQCIEhfoQqqtkJIp+o9o2bK
KJ+OgATy6UA5mE/EMDqeQw9mAiAOMV9Ak6r/YoMI0M3mOGwq00NSvAJTWUmxqras
0c6voA==
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
MIIBLjCB1aADAgECAgEDMAoGCCqGSM49BAMCMA8xDTALBgNVBAMTBHJvb3QwIBcN
MjAwMTAxMDAwMDAwWhgPMjEwMDAxMDEwMDAwMDBaMA8xDTALBgNVBAMTBHJvb3Qw
WTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASn0CTqFY7wDvPzTMhAyCVwTZSS+w8t
E7UHY8zQnohhYZgqGEKfmTxUvQOqQEBJ76TV6wwbPiMnxkmJKGtM+8aZoyAwHjAO
BgNVHQ8BAf8EBAMCAgQwDAYDVR0TAQH/BAIwADAKBggqhkjOPQQDAgNIADBFAiBT
oW3AoZX/Za1Ug9qXIbRm1mGfSBV9RRxhtBphPB3UjgIhAPc76pJkmI+nDgR2RyDi
htYY/RqjULBiWwgmIggnkrY7
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
MIIBaTCCAQ+gAwIBAgIBBDAKBggqhkjOPQQDAjAPMQ0wCwYDVQQDEwRyb290MCAX
DTIwMDEwMTAwMDAwMFoYDzIxMDAwMTAxMDAwMDAwWjARMQ8wDQYDVQQDEwZzZXJ2
ZXIwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAARjlEwudtUoHurVwV1iHn7IjTas
R9OykEXPFaVvmDoA3nZY6ONunRANm9g1I1l+nm0fEdkBpR0t+CK5FpGPFwQio1gw
VjAOBgNVHQ8BAf8EBAMCAgQwDwYDVR0TAQH/BAUwAwEB/zAdBgNVHQ4EFgQULg5B
hzWWDHzHwn1Km/eeWhx6xDEwFAYDVR0RBA0wC4IJaC5leGFtcGxlMAoGCCqGSM49
BAMCA0gAMEUCIQCKYNf/MgQVByebjLG1btc19xvbBjyU4vN5vNJU2r0K5QIgSPNn
Fn31bf+BH8aOPbvSLBZtQ291eWgPadw4fMs0t2Q=
-----END CERTIFICATE-----
";

    #[test]
    fn given_a_ca_as_server_certificate_it_checks_dates_name_and_issuer() {
        let all: Vec<CertificateDer> = CertificateDer::pem_slice_iter(CERTIFICATES.as_bytes())
            .map(|c| c.expect("a certificate"))
            .collect();
        let [root, other, not_a_ca, server] = &all[..] else {
            panic!("four certificates");
        };
        let check = |trusted: &CertificateDer<'static>, name: &str, year: u64| {
            let verifier = OwnCertificate {
                trusted: vec![trusted.clone()],
                provider: tls_provider(),
            };
            let now = Duration::from_secs((year - 1970) * 31_556_952 + 86_400);
            let now = UnixTime::since_unix_epoch(now);
            let name = ServerName::try_from(name).expect("a name");
            let done = verifier.verify_server_cert(server, &[], &name, &[], now);
            done.map(|_| ()).map_err(|e| tls_message(&e))
        };
        for trusted in [root, server] {
            assert_eq!(check(trusted, "h.example", 2026), Ok(()));
            let why = |name: &str, year: u64| check(trusted, name, year).expect_err("refused");
            assert!(why("h.example", 2019).contains("is before 2020-01-01T00:00:00Z"));
            assert!(why("h.example", 2101).contains("is after 2100-01-01T00:00:00Z"));
            assert!(why("g.example", 2026).ends_with("not g.example"));
        }
        for trusted in [other, not_a_ca] {
            let why = check(trusted, "h.example", 2026).expect_err("refused");
            assert!(why.ends_with("signed by unknown authority"), "{why}");
        }
    }
}
