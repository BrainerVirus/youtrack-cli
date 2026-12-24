//! `ytrack api`: a raw REST request. Its field syntax is gh's (Copyright (c) 2019 GitHub Inc.,
//! MIT; see NOTICE).

use std::collections::BTreeMap;
use std::io::Read;
use std::time::Instant;

use crate::config::App;
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::{Client, Headers, Response, Url, canonical, go_duration};
use crate::jq::{Escape, Json, Reader, quote};
use crate::output::{print, print_text, write_json};

/// A parameter of -f or -F.
enum Param {
    Null,
    Bool(bool),
    Int(i64),
    Text(String),
    List(Vec<Param>),
    Map(Params),
}

type Params = BTreeMap<String, Param>;

impl Param {
    /// The type's name in Go, which the error messages show.
    fn kind(&self) -> &'static str {
        match self {
            Param::Null => "<nil>",
            Param::Bool(_) => "bool",
            Param::Int(_) => "int",
            Param::Text(_) => "string",
            Param::List(_) => "[]interface {}",
            Param::Map(_) => "map[string]interface {}",
        }
    }

    fn json(&self, out: &mut String) {
        match self {
            Param::Null => out.push_str("null"),
            Param::Bool(b) => out.push_str(&b.to_string()),
            Param::Int(n) => out.push_str(&n.to_string()),
            Param::Text(s) => quote(out, s, Escape::Html),
            Param::List(items) => {
                out.push('[');
                for (i, p) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    p.json(out);
                }
                out.push(']');
            }
            Param::Map(m) => params_json(m, out),
        }
    }
}

fn params_json(m: &Params, out: &mut String) {
    out.push('{');
    for (i, (k, p)) in m.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        quote(out, k, Escape::Html);
        out.push(':');
        p.json(out);
    }
    out.push('}');
}

/// A file, or standard input for "-".
fn read_file(name: &str) -> std::result::Result<Vec<u8>, String> {
    if name == "-" {
        let mut all = vec![];
        return match std::io::stdin().read_to_end(&mut all) {
            Ok(_) => Ok(all),
            Err(e) => Err(format!("read /dev/stdin: {e}")),
        };
    }
    std::fs::read(name).map_err(|e| {
        let why = e.to_string();
        let why = why.split(" (os error").next().unwrap_or_default();
        let (verb, why) = match e.kind() {
            std::io::ErrorKind::IsADirectory => ("read", "is a directory".into()),
            _ => ("open", why.to_lowercase()),
        };
        format!("{verb} {name}: {why}")
    })
}

/// A -F value: true, false, null and integers are JSON, "@file" is a file's content.
fn typed(v: &str) -> std::result::Result<Param, String> {
    if let Some(file) = v.strip_prefix('@').filter(|f| !f.is_empty()) {
        let bytes = read_file(file)?;
        return Ok(Param::Text(String::from_utf8_lossy(&bytes).into_owned()));
    }
    if let Ok(n) = v.parse() {
        return Ok(Param::Int(n));
    }
    Ok(match v {
        "true" => Param::Bool(true),
        "false" => Param::Bool(false),
        "null" => Param::Null,
        v => Param::Text(v.into()),
    })
}

/// The map under `key`, made if there is none.
fn map_under<'a>(m: &'a mut Params, key: &str) -> std::result::Result<&'a mut Params, String> {
    let own = m
        .entry(key.into())
        .or_insert_with(|| Param::Map(Params::new()));
    let kind = own.kind();
    match own {
        Param::Map(m) => Ok(m),
        _ => Err(format!(
            "expected map type under {}, got {kind}",
            quoted(key)
        )),
    }
}

/// The last map of the list under `key`, or a new one if that has `next` already.
fn item_under<'a>(
    m: &'a mut Params,
    key: &str,
    next: &str,
) -> std::result::Result<&'a mut Params, String> {
    let own = m.entry(key.into()).or_insert(Param::List(vec![]));
    let kind = own.kind();
    let Param::List(items) = own else {
        return Err(format!(
            "expected array type under {}, got {kind}",
            quoted(key)
        ));
    };
    let reuse = matches!(items.last(), Some(Param::Map(last))
        if matches!(last.get(next), None | Some(Param::List(_))));
    if !reuse {
        items.push(Param::Map(Params::new()));
    }
    match items.last_mut() {
        Some(Param::Map(m)) => Ok(m),
        _ => Err(String::new()),
    }
}

/// Adds one key=value. Keys nest: project[id]=0-1, tags[][name]=x.
fn add_field(params: &mut Params, field: &str, magic: bool) -> std::result::Result<(), String> {
    let mut keys: Vec<&str> = vec![];
    let (mut start, mut value) = (0, None);
    for (i, c) in field.bytes().enumerate() {
        match c {
            b'[' => {
                if start == 0 {
                    keys.push(&field[..i]);
                }
                start = i + 1;
            }
            b']' => keys.push(&field[start..i]),
            b'=' => {
                if start == 0 {
                    keys.push(&field[..i]);
                }
                value = Some(i);
                break;
            }
            _ => {}
        }
    }
    let Some(last) = keys.last() else {
        return Err(format!("invalid key: {}", quoted(field)));
    };
    let value = match value {
        None if !last.is_empty() => {
            return Err(format!(
                "field {} requires a value separated by an '=' sign",
                quoted(field)
            ));
        }
        None => None,
        Some(at) if magic => Some(
            typed(&field[at + 1..])
                .map_err(|e| format!("error parsing {} value: {e}", quoted(&field[..at])))?,
        ),
        Some(at) => Some(Param::Text(field[at + 1..].into())),
    };
    let mut at = params;
    let mut list = false;
    let mut key = "";
    for k in keys {
        if k.is_empty() {
            list = true;
            continue;
        }
        if !key.is_empty() {
            at = if list {
                item_under(at, key, k)?
            } else {
                map_under(at, key)?
            };
            list = false;
        }
        key = k;
    }
    if !list {
        if at.contains_key(key) {
            return Err(format!(
                "unexpected override existing field under {}",
                quoted(key)
            ));
        }
        at.insert(key.into(), value.unwrap_or(Param::Null));
        return Ok(());
    }
    // A typed null empties the list, as in gh.
    let Some(value) = value.filter(|v| !matches!(v, Param::Null)) else {
        at.insert(key.into(), Param::List(vec![]));
        return Ok(());
    };
    let own = at.entry(key.into()).or_insert(Param::List(vec![]));
    let kind = own.kind();
    match own {
        Param::List(items) => {
            items.push(value);
            Ok(())
        }
        _ => Err(format!(
            "expected array type under {}, got {kind}",
            quoted(key)
        )),
    }
}

/// Go's url.QueryEscape, but the characters of YouTrack's fields syntax stay readable.
fn escape_value(v: &str) -> String {
    let mut out = String::new();
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~(),$".contains(&b) {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn add_param(query: &mut String, key: &str, value: &str) {
    if !query.is_empty() {
        query.push('&');
    }
    query.push_str(&format!("{}={}", escape_value(key), escape_value(value)));
}

/// Adds parameters to the query. A list repeats its key, as YouTrack reads several values.
fn add_params(query: &mut String, params: &Params) -> Result<()> {
    for (key, p) in params {
        let one = std::slice::from_ref(p);
        let values = match p {
            Param::List(items) => items,
            _ => one,
        };
        for v in values {
            let text = match v {
                Param::Null => String::new(),
                Param::Text(s) => s.clone(),
                Param::Int(n) => n.to_string(),
                Param::Bool(b) => b.to_string(),
                _ => {
                    return usage(format!(
                        "parameter {}: nested values are only allowed in a request body (use -X POST)",
                        quoted(key)
                    ));
                }
            };
            add_param(query, key, &text);
        }
    }
    Ok(())
}

/// Splits a path given by the user into one under /api and its query. A whole URL is accepted
/// only on the configured host, so that the token goes nowhere else.
fn normalize(given: &str, service: &str) -> Result<(String, String)> {
    let mut p = given.to_string();
    if given.contains("://") {
        let elsewhere = || {
            usage(format!(
                "URL {} is not on the configured host {service}; pass a path such as /issues",
                quoted(given)
            ))
        };
        let scheme = given.split("://").next().unwrap_or_default();
        if !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        {
            return elsewhere();
        }
        let u = match Url::parse(given) {
            Ok(u) => u,
            Err(e) => return usage(format!("invalid URL {}: {e}", quoted(given))),
        };
        let base = Url::parse(service).map_err(Fault::Other)?;
        let prefix = base.path.trim_end_matches('/');
        let rest = u.path.strip_prefix(prefix);
        let rest = rest.filter(|r| prefix.is_empty() || r.is_empty() || r.starts_with('/'));
        let same = u.scheme == base.scheme && u.host.eq_ignore_ascii_case(&base.host);
        let Some(rest) = rest.filter(|_| same) else {
            return elsewhere();
        };
        p = match u.query.as_deref() {
            Some("") | None => rest.into(),
            Some(q) => format!("{rest}?{q}"),
        };
    }
    let (path, query) = p.split_once('?').unwrap_or((&p, ""));
    let mut path = path.to_string();
    if !path.starts_with('/') {
        path.insert(0, '/');
    }
    if path != "/api" && !path.starts_with("/api/") {
        path = format!("/api{}", path.strip_suffix('/').unwrap_or(&path));
    }
    Ok((path, query.into()))
}

/// A query key with its escapes undone; None when they are broken.
fn key_of(part: &str) -> Option<String> {
    let key = part.split('=').next().unwrap_or_default();
    let (b, mut out, mut i) = (key.as_bytes(), vec![], 0);
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// YouTrack sends only $type and id when the request names no fields: says how to get the rest.
fn hint_fields(query: &str, body: &[u8]) {
    if query
        .split('&')
        .any(|p| key_of(p).as_deref() == Some("fields"))
    {
        return;
    }
    let bare = |v: &Json| matches!(v, Json::Obj(entries) if entries.iter().all(|(k, _)| k == "$type" || k == "id"));
    let only = match Reader::document(body) {
        Ok(Json::Arr(items)) => !items.is_empty() && items.iter().all(bare),
        Ok(v) => bare(&v),
        Err(_) => false,
    };
    if only {
        eprintln!(
            "ytrack: YouTrack returned only $type and id; name the attributes you need with --fields, e.g. --fields login,fullName"
        );
    }
}

/// JSON text without blanks between tokens and with <, > and & escaped, as Go's encoder copies a
/// raw value.
fn compact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut inside, mut escaped) = (false, false);
    for c in text.chars() {
        match c {
            ' ' | '\t' | '\r' | '\n' if !inside => continue,
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
                continue;
            }
            '"' if !escaped => inside = !inside,
            _ => {}
        }
        escaped = c == '\\' && !escaped;
        out.push(c);
    }
    out
}

struct Call<'a> {
    client: &'a Client,
    method: String,
    path: String,
    headers: Headers,
    body: Option<Vec<u8>>,
    include: bool,
}

impl Call<'_> {
    fn send(&self, query: &str) -> Result<Response> {
        let target = if query.is_empty() {
            self.path.clone()
        } else {
            format!("{}?{query}", self.path)
        };
        let r = self
            .client
            .send(&self.method, &target, &self.headers, self.body.as_deref())?;
        if self.include {
            let mut head = format!("{} {}\n", r.proto, r.status);
            for (name, value) in &r.headers {
                head += &format!("{name}: {value}\n");
            }
            print((head + "\n").as_bytes())?;
        }
        self.client.check(&r)?;
        Ok(r)
    }

    /// All the items of a collection as one JSON array. $skip and $top in the path set the start
    /// and the page size. A server may cap $top, so a short first page does not end the walk.
    fn all_pages(&self, query: &str) -> Result<Vec<u8>> {
        let (mut skip, mut top) = (0usize, 100usize);
        let mut rest = vec![];
        for part in query.split('&').filter(|p| !p.is_empty()) {
            let value = part.split_once('=').map_or("", |(_, v)| v);
            let number = value.parse::<usize>().ok();
            match key_of(part).as_deref() {
                Some("$skip") => match number {
                    Some(n) => skip = n,
                    None => return usage(format!("invalid $skip {}", quoted(value))),
                },
                Some("$top") => match number.filter(|n| *n > 0) {
                    Some(n) => top = n,
                    None => return usage(format!("invalid $top {}", quoted(value))),
                },
                _ => rest.push(part),
            }
        }
        let mut base = rest.join("&");
        if !base.is_empty() {
            base.push('&');
        }
        let limit = self.client.timeout * 10;
        let started = Instant::now();
        let (mut all, mut first, mut cap) = (String::from("["), true, top);
        loop {
            if started.elapsed() > limit {
                return Err(Fault::Other(format!(
                    "paginated request stopped after {} (10 times the request timeout)",
                    go_duration(limit)
                )));
            }
            let r = self.send(&format!("{base}$skip={skip}&$top={top}"))?;
            let bytes = &r.received[..];
            let mut page = Reader::new(bytes);
            let start = page.peek().map_or(0, |_| page.offset());
            let count = match page.value(0) {
                Ok(Json::Arr(items)) => items.len(),
                Ok(Json::Null) => 0,
                _ => {
                    return Err(Fault::Other(format!(
                        "--paginate needs an endpoint that returns a JSON array (a collection such as /issues or /users); {} returned something else: drop --paginate",
                        self.path
                    )));
                }
            };
            if count > 0 {
                if all.len() > 1 {
                    all.push(',');
                }
                let items = &bytes[start + 1..page.offset() - 1];
                all += &compact(&String::from_utf8_lossy(items));
            }
            if count == 0 || (!first && count < cap) {
                return Ok((all + "]\n").into_bytes());
            }
            if first {
                cap = top.min(count);
            }
            first = false;
            skip += count;
        }
    }
}

pub fn run(app: &App, p: &Parsed) -> Result<()> {
    let [given] = &p.args[..] else {
        return usage("expected one argument: the API path, e.g. /issues");
    };
    let (raw, magic) = (p.list("raw-field"), p.list("field"));
    let input = p.text("input");
    let mut method = p.text("method").to_uppercase();
    if !p.changed("method") && !(raw.is_empty() && magic.is_empty() && input.is_empty()) {
        // Parameters that only shape a read are almost always a GET without -X.
        let reads = |f: &String| {
            let key = f.split('=').next().unwrap_or_default();
            matches!(key, "query" | "fields" | "$top" | "$skip" | "customFields")
        };
        if input.is_empty() && raw.iter().chain(magic).all(reads) {
            return usage(
                "-f/-F without -X sends a POST, which creates or changes data (a POST to /issues creates an issue); these parameters only read: add -X GET to read, or -X POST to send the POST",
            );
        }
        method = "POST".into();
    }
    if !p.text("jq").is_empty() && !p.text("template").is_empty() {
        return usage("cannot use `--jq` and `--template` together");
    }
    let paginate = p.on("paginate");
    if paginate && method != "GET" {
        return usage("--paginate only works with GET requests");
    }
    if p.on("slurp") && !paginate {
        return usage("--slurp requires --paginate");
    }
    let from_stdin = |f: &String| f.split_once('=').is_some_and(|(_, v)| v == "@-");
    if input == "-" && magic.iter().any(from_stdin) {
        return usage("--input - and a -F value of @- cannot both read standard input");
    }

    let (client, host) = app.client()?;
    let (path, mut query) = normalize(given, &host.url)?;
    let fields = p.text("fields");
    if !fields.is_empty() {
        let named = |part: &str| part.split('=').next() == Some("fields");
        if query.split('&').any(named) {
            return usage("--fields conflicts with fields= in the path");
        }
        add_param(&mut query, "fields", fields);
    }
    let mut params = Params::new();
    for (list, magic) in [(raw, false), (magic, true)] {
        for f in list {
            add_field(&mut params, f, magic).or_else(usage)?;
        }
    }
    let mut body = None;
    if !input.is_empty() {
        body = Some(read_file(input).map_err(Fault::Other)?);
        add_params(&mut query, &params)?;
    } else if method == "GET" || method == "HEAD" {
        add_params(&mut query, &params)?;
    } else if !params.is_empty() {
        let mut text = String::new();
        params_json(&params, &mut text);
        body = Some(text.into_bytes());
    }
    let mut headers = Headers::new();
    for h in p.list("header") {
        match h.split_once(':') {
            Some((name, value)) if !name.trim().is_empty() => {
                headers.push((canonical(name.trim()), value.trim().into()));
            }
            _ => {
                return usage(format!("header {} must be in key:value format", quoted(h)));
            }
        }
    }
    // YouTrack answers 415 to a body without a JSON content type.
    let typed = headers.iter().find(|(n, _)| n == "Content-Type");
    if body.is_some() && typed.is_none_or(|(_, v)| v.is_empty()) {
        headers.retain(|(n, _)| n != "Content-Type");
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    let call = Call {
        client: &client,
        method,
        path,
        headers,
        body,
        include: p.on("include"),
    };
    let silent = p.on("silent");
    if paginate {
        let all = call.all_pages(&query)?;
        if silent {
            return Ok(());
        }
        hint_fields(&query, &all);
        return write_json(&app.io, p, &all);
    }
    let r = call.send(&query)?;
    if r.code == 204 || call.method == "HEAD" {
        return Ok(());
    }
    if silent {
        return r.body().map(|_| ()).map_err(Fault::Other);
    }
    let kind = r.header("Content-Type");
    let json = ["/json", "+json"].iter().any(|t| {
        kind.match_indices(t)
            .any(|(i, _)| matches!(kind[i + t.len()..].chars().next(), None | Some(';')))
    });
    if json || !p.text("jq").is_empty() || !p.text("template").is_empty() {
        let body = r.body().map_err(Fault::Other)?;
        hint_fields(&query, body);
        return write_json(&app.io, p, body);
    }
    // Text goes out as it arrives, so what came before an error is printed.
    if let Err(why) = r.body() {
        print(&r.received)?;
        return Err(Fault::Other(why));
    }
    print_text(&app.io, &r.received)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(fields: &[&str], magic: bool) -> std::result::Result<String, String> {
        let mut params = Params::new();
        for f in fields {
            add_field(&mut params, f, magic)?;
        }
        let mut out = String::new();
        params_json(&params, &mut out);
        Ok(out)
    }

    #[test]
    fn given_nested_fields_it_builds_the_body_gh_builds() {
        let nested = body(
            &[
                "p[id]=0-1",
                "t[][n]=x",
                "t[][m]=2",
                "t[][n]=y",
                "e[]",
                "b=true",
            ],
            true,
        );
        let want = r#"{"b":true,"e":[],"p":{"id":"0-1"},"t":[{"m":2,"n":"x"},{"n":"y"}]}"#;
        assert_eq!(nested, Ok(want.into()));
        assert_eq!(
            body(&["a=1", "b=null"], false),
            Ok(r#"{"a":"1","b":"null"}"#.into())
        );
        let twice = body(&["a=1", "a[]=2"], false);
        assert_eq!(
            twice,
            Err("expected array type under \"a\", got string".into())
        );
    }

    #[test]
    fn given_a_path_it_puts_it_under_api_and_refuses_other_hosts() {
        let at =
            |p: &str| normalize(p, "https://h.io/youtrack").map_err(|f| f.message().to_string());
        let want = |p: &str, q: &str| Ok((p.to_string(), q.to_string()));
        assert_eq!(at("issues/"), want("/api/issues", ""));
        assert_eq!(at("/api/issues?a=b"), want("/api/issues", "a=b"));
        assert_eq!(at("HTTPS://H.io/youtrack/api/x?q"), want("/api/x", "q"));
        for other in [
            "https://evil.io/youtrack/api/x",
            "http://h.io/youtrack/api/x",
            "https://h.io/youtrackx/api",
        ] {
            assert!(
                at(other).is_err_and(|e| e.contains("is not on the configured host")),
                "{other}"
            );
        }
    }

    #[test]
    fn given_a_page_it_copies_items_as_gos_encoder_does() {
        assert_eq!(
            compact(r#"{"a" : "< \" >", "b": [ 1.50 ]}"#),
            r#"{"a":"\u003c \" \u003e","b":[1.50]}"#
        );
    }
}
