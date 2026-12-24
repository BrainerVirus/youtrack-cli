//! `ytrack issue`, and what every command about one issue shares: naming it, its host and its
//! errors.

mod keywords;
pub mod model;

mod list;
mod read;
mod write;

use crate::config::{App, Config, Host, env, is_fenced};
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::{Client, Url, escape_segment, unescape};
use crate::unicode;

/// Runs the command at `path`.
pub fn run(app: &App, path: &str, p: &Parsed) -> Result<()> {
    match path.strip_prefix("issue ").unwrap_or_default() {
        "list" => {
            p.no_args()?;
            list::issue_list(app, p)
        }
        "create" | "edit" | "command" | "delete" | "link" | "unlink" | "watch" | "unwatch"
        | "vote" | "unvote" => write::run(app, path, p),
        _ => read::run(app, path, p),
    }
}

/// An issue named on the command line.
#[derive(Debug, PartialEq)]
pub struct Ref {
    pub id: String,
    /// The service URL of an issue given as a URL, else "".
    pub service_url: String,
}

/// APP-123 or the database ID 2-1234.
fn is_id(s: &str) -> bool {
    let Some((key, number)) = s.rsplit_once('-') else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let word = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    digits(number)
        && (digits(key) || key.starts_with(|c: char| c.is_ascii_alphabetic()) && word(key))
}

/// Whether a URL was pasted without its scheme: a host name with a dot, or any with a port, then a
/// path.
fn lacks_scheme(s: &str) -> bool {
    let Some((host, path)) = s.split_once('/') else {
        return false;
    };
    let label = |l: &str| {
        !l.is_empty()
            && l.chars()
                .all(|c| unicode::letter(c) || unicode::number(c) || c == '-')
    };
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (name, true)
        }
        _ => (host, false),
    };
    let address = name
        .strip_prefix('[')
        .and_then(|n| n.strip_suffix(']'))
        .is_some_and(|n| {
            !n.is_empty()
                && n.bytes()
                    .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.'))
        });
    let named = name.split('.').all(label) && (port || name.contains('.'));
    (named || port && address) && !path.contains(|c: char| c.is_ascii_whitespace())
}

/// The service path and the ID in [prefix]/issue/APP-123[/slug] or
/// [prefix]/projects/APP/issues/APP-123[/slug].
fn split_path(path: &str) -> Option<(&str, &str)> {
    let first = |s: &'_ str| s.find('/').unwrap_or(s.len());
    for (at, mark) in path.match_indices("/issue/") {
        let rest = &path[at + mark.len()..];
        if first(rest) > 0 {
            return Some((&path[..at], &rest[..first(rest)]));
        }
    }
    path.match_indices("/projects/").find_map(|(at, mark)| {
        let (project, rest) = path[at + mark.len()..].split_once('/')?;
        let rest = rest
            .strip_prefix("issues/")
            .filter(|_| !project.is_empty())?;
        (first(rest) > 0).then(|| (&path[..at], &rest[..first(rest)]))
    })
}

/// Reads an issue ID or an issue URL with any slug, query or fragment.
pub fn parse_ref(arg: &str) -> Result<Ref> {
    let mut raw = arg.to_string();
    if !arg.contains("://") {
        if is_id(arg) {
            return Ok(Ref {
                id: arg.into(),
                service_url: String::new(),
            });
        }
        if !lacks_scheme(arg) {
            return usage(format!(
                "invalid issue {}: expected an ID such as APP-123 or an issue URL",
                quoted(arg)
            ));
        }
        raw.insert_str(0, "https://");
    }
    let shown = quoted(arg);
    let Some(url) = Url::parse(&raw).ok().filter(|u| !u.host.is_empty()) else {
        return usage(format!("invalid issue URL {shown}"));
    };
    let path = unescape(&url.path);
    match split_path(&path).filter(|(_, id)| is_id(id)) {
        Some((prefix, id)) => Ok(Ref {
            id: id.into(),
            service_url: format!("{}://{}{prefix}", url.scheme, url.host),
        }),
        None => usage(format!(
            "invalid issue URL {shown}: expected .../issue/APP-123 or .../projects/APP/issues/APP-123"
        )),
    }
}

fn as_usage(f: Fault) -> Fault {
    match f {
        Fault::Other(msg) => Fault::Usage {
            msg,
            suggest: vec![],
        },
        f => f,
    }
}

impl Ref {
    /// The service URL that may pick the host, "" when --host or $YTRACK_HOST does.
    ///
    /// Naming another host there is a usage error. A pasted link must not pick where a token or a
    /// change goes: $YTRACK_TOKEN goes only to a logged-in host, and so does every `write`.
    pub fn picks(&self, app: &App, c: &Config, write: bool) -> Result<&str> {
        if self.service_url.is_empty() {
            return Ok("");
        }
        let want = Host::parse(&self.service_url).map_err(as_usage)?.key;
        let named = [
            ("--host", app.host_flag.clone()),
            ("YTRACK_HOST", env("YTRACK_HOST")),
        ];
        let known = c.host(&want).is_some();
        if write && !known && named.iter().all(|(_, v)| v.is_empty()) {
            return Err(Fault::Other(format!(
                "refusing to change an issue on {want}, which is not a logged-in host; run `ytrack auth login --host {want}` or pass --host {want}"
            )));
        }
        if let Some((name, value)) = named.iter().find(|(_, v)| !v.is_empty()) {
            let have = Host::parse(value).map_err(as_usage)?.key;
            return if have == want {
                Ok("")
            } else {
                usage(format!("the issue URL is on {want} but {name} is {have}"))
            };
        }
        if !known && !env("YTRACK_TOKEN").is_empty() {
            return Err(Fault::Other(format!(
                "refusing to send YTRACK_TOKEN to {want}, which is not a logged-in host; pass --host {want} to allow it"
            )));
        }
        if known && is_fenced(c, &want) {
            return usage(format!(
                "the issue URL is on {want}, which `auth paths` ties to other folders; pass --host {want} to use it here, or tie this folder to it with `ytrack auth paths add '<dir>/**' --host {want}`"
            ));
        }
        Ok(&self.service_url)
    }
}

/// Runs `run` with a client for the host of `issue`; see `App::with_issue_host`.
pub fn on_issue<T>(
    app: &App,
    issue: &Ref,
    write: bool,
    run: impl FnMut(&Client, &Host) -> Result<T>,
) -> Result<T> {
    let c = Config::load()?;
    let service_url = issue.picks(app, &c, write)?;
    app.with_issue_host_in(&c, &issue.id, service_url, write, run)
}

pub fn issue_url(host: &Host, id: &str) -> String {
    format!("{}/issue/{}", host.url, escape_segment(id))
}

pub fn comment_url(host: &Host, id: &str, comment: &str) -> String {
    format!("{}#focus=Comments-{comment}.0-0", issue_url(host, id))
}

/// Says `msg` for a 404, followed by why its host was asked. It stays a 404, which
/// `App::with_issue_host` looks for.
pub fn not_found_as(f: Fault, client: &Client, msg: &str) -> Fault {
    match f {
        Fault::Api {
            status: 404, code, ..
        } => Fault::Api {
            status: 404,
            code,
            msg: format!("{msg}{}", client.hint()),
        },
        f => f,
    }
}

/// Says that the issue was not found for a 404.
pub fn not_found(f: Fault, client: &Client, host: &Host, id: &str) -> Fault {
    let key = &host.key;
    not_found_as(
        f,
        client,
        &format!("issue {id} not found on {key} (or you cannot see it)"),
    )
}

/// `s` as one shell word, for a command line to copy.
pub fn shell_arg(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._/@+-".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.into()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_an_id_or_an_issue_url_it_finds_the_issue_and_its_host() {
        for (arg, id, service_url) in [
            ("APP-123", "APP-123", ""),
            ("2-1234", "2-1234", ""),
            (
                "https://a.example/issue/APP-1",
                "APP-1",
                "https://a.example",
            ),
            (
                "HTTP://a.example:8080/youtrack/issue/APP-1/a-slug?x=1#focus=2",
                "APP-1",
                "http://a.example:8080/youtrack",
            ),
            (
                "a.example/projects/APP/issues/APP-1",
                "APP-1",
                "https://a.example",
            ),
            (
                "localhost:8080/issue/APP-1",
                "APP-1",
                "https://localhost:8080",
            ),
            ("[::1]:80/issue/APP-1", "APP-1", "https://[::1]:80"),
        ] {
            let want = Ref {
                id: id.into(),
                service_url: service_url.into(),
            };
            assert_eq!(parse_ref(arg).unwrap(), want, "{arg}");
        }
    }

    #[test]
    fn given_anything_else_it_says_what_an_issue_looks_like() {
        for (arg, why) in [
            ("APP", "expected an ID"),
            ("1A-2", "expected an ID"),
            ("host/issue/APP-1", "expected an ID"),
            ("a.example/issue/A 1", "expected an ID"),
            ("https:///issue/APP-1", "invalid issue URL"),
            (
                "https://a.example/issues/APP-1",
                "expected .../issue/APP-123",
            ),
            (
                "https://a.example/issue/issue/APP-1",
                "expected .../issue/APP-123",
            ),
        ] {
            let f = parse_ref(arg).unwrap_err();
            assert!(f.message().contains(why), "{arg}: {}", f.message());
        }
    }
}
