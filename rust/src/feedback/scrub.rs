//! Removes private data from text bound for a public issue: work data never leaves the machine.
//!
//! Each rule replaces what it finds with a placeholder. In order: tokens and secret-like strings,
//! URLs, git remotes, query strings, e-mail addresses, the home folder in every spelling, the project
//! folder's names, known YouTrack hosts, IP addresses, people, this machine's name, issue IDs and
//! project short names. The order matters: an e-mail address goes whole, before a host in it.
//!
//! It cannot recognize what it does not know: names of other people and of saved searches stay, so
//! the preview must be read.

use std::cmp::Reverse;
use std::net::IpAddr;
use std::path::{Component, Path};

use crate::fold::{lower, same_text};
use crate::http::{Url, unescape};
use crate::jq::Regex;

const ISSUE_ID: &str = r"(?i)\b([A-Z][A-Z0-9_]+)-[0-9]+\b";
const CLOUD: &str = r"(?i)\b[a-z0-9][a-z0-9-]*\.(youtrack\.cloud|myjetbrains\.com)\b";
const SECRET: &str =
    r#"(?i)\b(token|password|passwd|secret|api[_-]?key)(["']?\s*[:=]\s*["']?)([^\s"',&]+)"#;
const URL: &str = r#"\b[A-Za-z][A-Za-z0-9+.-]*://[^\s"'<>()\[\]{}`]+"#;
const QUERY: &str = r#"\?[A-Za-z0-9_.%~+\[\]-]+=[^\s"'<>()`]*"#;
/// It ends in a label that starts with a letter: user@192.0.2.1 is an address, not an e-mail.
const EMAIL: &str = r"[\p{L}\p{N}._%+-]+@[\p{L}\p{N}-]+(\.[\p{L}\p{N}-]+)*\.\p{L}[\p{L}\p{N}-]*";
/// user@host:path with a / or .git, so a check id such as token@host:8080 is not one.
const REMOTE: &str = r"\b[A-Za-z0-9._-]+@[A-Za-z0-9.-]+:([A-Za-z0-9._~-]+/[A-Za-z0-9._~/-]+|[A-Za-z0-9._~-]+\.git\b)";
/// Any user's home folder made into one name, with what follows: -home-x-…, C--Users-x-….
const MANGLED: &str =
    r"(?i)(^|[^A-Za-z0-9._-])(?:[a-z]-)?-(?:home|Users)-[A-Za-z0-9._]+(-[A-Za-z0-9._-]*)?";
const HOMES: &str = r#"(?i)(/home/|/Users/|\b[A-Z]:[\\/]Users[\\/])[^/\\\s"'`]+"#;

/// Values after "token:" and the like that are prose or settings, never a credential.
const NOT_SECRET: [&str; 20] = [
    "get", "post", "put", "patch", "delete", "head", "options", "bearer", "basic", "true", "false",
    "null", "nil", "none", "empty", "unset", "missing", "invalid", "expired", "required",
];

/// The start of NAME-123 words that are not issue IDs, unless a known project has that name.
const NOT_ISSUE: [&str; 25] = [
    "utf", "sha", "x86", "rfc", "iso", "md", "crc", "aes", "rsa", "ecdsa", "ed25519", "ipv", "tls",
    "ssl", "http", "win", "amd", "arm", "go", "rc", "beta", "alpha", "pre", "cve", "ghsa",
];

/// Folder names that say nothing about a project, and ytrack's own, which are public.
const GENERIC: [&str; 52] = [
    "documents",
    "projects",
    "project",
    "src",
    "source",
    "sources",
    "code",
    "dev",
    "development",
    "work",
    "personal",
    "repos",
    "repositories",
    "git",
    "github",
    "gitlab",
    "workspace",
    "workspaces",
    "desktop",
    "downloads",
    "home",
    "users",
    "go",
    "pkg",
    "tmp",
    "temp",
    "sandbox",
    "lab",
    "labs",
    "apps",
    "app",
    "oss",
    "private",
    "public",
    "misc",
    "playground",
    "clients",
    "worktrees",
    "cmd",
    "internal",
    "lib",
    "bin",
    "build",
    "docs",
    "test",
    "tests",
    "scripts",
    "web",
    "ytrack",
    "youtrack",
    "youtrackcli",
    "",
];

/// The only place whose URLs stay.
const OWN_REPO: &str = "https://github.com/BrainerVirus/youtrack-cli";

/// What is private here.
#[derive(Default)]
pub struct Scrubber {
    pub home: String,
    /// Service URLs or host keys. Their order numbers them, and a URL and its key share a number.
    pub hosts: Vec<String>,
    /// Logins, full names and the system user name.
    pub people: Vec<String>,
    pub machine: String,
    /// Project short names.
    pub projects: Vec<String>,
    /// The names of the folders being worked in; any path that holds one is private.
    pub dirs: Vec<String>,
}

type Text = Vec<char>;

struct Match<'a> {
    text: &'a [char],
    groups: Vec<Option<(usize, usize)>>,
}

impl Match<'_> {
    /// A group's text, "" when it took no part; 0 is the whole match.
    fn get(&self, group: usize) -> String {
        let at = self.groups.get(group).copied().flatten();
        at.map_or(String::new(), |(a, b)| self.text[a..b].iter().collect())
    }
}

/// Replaces every match of `pattern` by what `with` makes of it. No pattern here matches nothing.
fn replace(text: &mut Text, pattern: &str, mut with: impl FnMut(&Match) -> String) -> bool {
    let Ok(re) = Regex::new(pattern) else {
        // Sending unscrubbed text is worse than sending none.
        text.clear();
        return false;
    };
    let mut out = Text::new();
    let mut at = 0;
    while let Some(groups) = re.find(text, at) {
        let (start, end) = groups[0].unwrap_or_default();
        out.extend(&text[at..start]);
        out.extend(with(&Match { text, groups }).chars());
        if end <= at {
            break;
        }
        at = end;
    }
    if at == 0 {
        return false;
    }
    out.extend(&text[at..]);
    let changed = out != *text;
    *text = out;
    changed
}

/// Escapes text for a pattern.
fn literal(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if r"\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Replaces every occurrence in any case.
fn replace_fold(text: &mut Text, old: &str, new: &str) {
    if !old.is_empty() {
        replace(text, &format!("(?i){}", literal(old)), |_| new.into());
    }
}

/// Replaces `core` between characters no name has, until none is left: neighbours share theirs.
fn replace_between(text: &mut Text, flags: &str, core: &str, new: &str) {
    let pattern = format!(r"{flags}(^|[^\p{{L}}\p{{N}}_])(?:{core})($|[^\p{{L}}\p{{N}}_])");
    while replace(text, &pattern, |m| m.get(1) + new + &m.get(2)) {}
}

fn replace_word(text: &mut Text, old: &str, new: &str) {
    replace_between(text, "(?i)", &literal(old), new);
}

/// Placeholders, held back as marks that no later rule can match.
#[derive(Default)]
struct Marks(Vec<String>);

impl Marks {
    fn add(&mut self, placeholder: &str) -> String {
        self.0.push(placeholder.into());
        format!("\0{}\0", self.0.len() - 1)
    }
}

fn has_letter(s: &str) -> bool {
    s.chars().any(char::is_alphabetic)
}

/// Whether a name is long enough to be one: three bytes, as Go counts, with a letter.
fn is_name(s: &str) -> bool {
    s.len() >= 3 && has_letter(s)
}

pub fn is_issue_id(word: &str) -> bool {
    let text: Text = word.chars().collect();
    let whole = Some((0, text.len()));
    let found = Regex::new(ISSUE_ID).map(|re| re.find(&text, 0));
    found.is_ok_and(|m| m.is_some_and(|m| m[0] == whole))
}

/// A spelling of a known host.
struct HostName {
    name: String,
    placeholder: String,
    /// Replaced only as a whole word: the name of a Cloud instance.
    word: bool,
}

/// Every spelling of the hosts, longest first, so a URL goes before the host name in it.
fn host_names(hosts: &[String]) -> Vec<HostName> {
    let mut out: Vec<HostName> = vec![];
    let mut keys: Vec<String> = vec![];
    let cloud = Regex::new(CLOUD);
    for h in hosts {
        let raw = h.trim_end_matches('/');
        let url = Url::parse(raw).ok().filter(|u| !u.host.is_empty());
        let key = match &url {
            Some(u) => format!("{}{}", u.host, unescape(&u.path).trim_end_matches('/')),
            None => raw.into(),
        };
        let key = lower(&key);
        let number = keys.iter().position(|k| *k == key).unwrap_or_else(|| {
            keys.push(key.clone());
            keys.len() - 1
        });
        let mut add = |name: &str, word| {
            out.push(HostName {
                name: name.into(),
                placeholder: format!("<host-{}>", number + 1),
                word,
            });
        };
        if url.is_some() {
            add(raw, false);
        }
        add(&key, false);
        let name = key.split('/').next().unwrap_or_default();
        add(name, false);
        if let Some((host, _)) = name.split_once(':') {
            add(host, false);
        }
        let text: Text = name.chars().collect();
        let on_cloud = cloud.as_ref().is_ok_and(|re| re.find(&text, 0).is_some());
        if let Some((instance, _)) = name
            .split_once('.')
            .filter(|(i, _)| on_cloud && i.len() >= 3)
        {
            add(instance, true);
        }
    }
    out.sort_by_key(|h| Reverse(h.name.len()));
    out
}

/// Keeps a link into ytrack's repository without its query, turns a URL on a known host into its
/// scheme, placeholder and path, and any other into <url>.
fn scrub_url(raw: &str, hosts: &[HostName], marks: &mut Marks) -> String {
    let link = raw.trim_end_matches(['.', ',', ';']);
    let trail = &raw[link.len()..];
    let parsed = Url::parse(link).ok();
    let authority = link.split_once("://").map_or("", |(_, rest)| {
        rest.split(['/', '?', '#']).next().unwrap_or_default()
    });
    let Some(u) = parsed else {
        return marks.add("<url>") + trail;
    };
    let (name, port) = match u.host.rsplit_once(':') {
        Some((name, port)) if !port.contains(']') => (name, port),
        _ => (u.host.as_str(), ""),
    };
    // Go refuses such a URL, as the one in "cannot reach http://host:8080: why".
    let colons = matches!(u.scheme.as_str(), "http" | "https")
        && name.contains(':')
        && !name.starts_with('[');
    if colons || !port.bytes().all(|b| b.is_ascii_digit()) {
        return marks.add("<url>") + trail;
    }
    if authority.contains('@') {
        // It names a person or an account, and may hold a password.
        let remote = u.scheme.contains("ssh") || u.scheme == "git";
        return marks.add(if remote { "<remote>" } else { "<url>" }) + trail;
    }
    let mut query = || match u.query.as_deref() {
        None | Some("") => String::new(),
        Some(_) => format!("?{}", marks.add("<query>")),
    };
    if link == OWN_REPO || link.starts_with(&format!("{OWN_REPO}/")) {
        return format!("{}://{}{}{}{trail}", u.scheme, u.host, u.path, query());
    }
    let name = name.trim_start_matches('[').trim_end_matches(']');
    let known = hosts
        .iter()
        .find(|h| !h.word && (same_text(&u.host, &h.name) || same_text(name, &h.name)));
    match known {
        Some(h) => {
            let query = query();
            let host = marks.add(&h.placeholder);
            format!("{}://{host}{}{query}{trail}", u.scheme, u.path)
        }
        None => marks.add("<url>") + trail,
    }
}

/// The spellings of the home folder: as given, with its links resolved, with the other slash, and
/// made into one name as agents do for session folders (/home/me is -home-me). Longest first.
fn home_forms(home: &str) -> Vec<String> {
    if home.len() <= 1 {
        return vec![];
    }
    let mut forms = vec![home.to_string()];
    if let Ok(real) = std::fs::canonicalize(home) {
        let real = real.to_string_lossy().into_owned();
        if real != home {
            forms.push(real);
        }
    }
    for f in forms.clone() {
        forms.extend([
            f.replace('\\', "/"),
            f.replace('/', "\\"),
            f.replace(['/', '\\', ':', '.'], "-"),
        ]);
    }
    forms.sort_by_key(|f| Reverse(f.len()));
    forms.dedup();
    forms
}

/// What a home folder made into one name becomes; `tail` follows it.
fn mangled_tail(tail: &str, marks: &mut Marks) -> String {
    if tail.trim_matches('-').is_empty() {
        format!("~{tail}")
    } else {
        format!("~-{}", marks.add("<path>"))
    }
}

/// Splits a folder name into its words: AcmeSecretProj and acme-secret-proj have three.
fn name_parts(name: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let chars: Text = name.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            parts.push(String::new());
            continue;
        }
        let before = i.checked_sub(1).map(|b| chars[b]);
        let starts = c.is_uppercase()
            && before.is_some_and(|b| {
                b.is_lowercase()
                    || b.is_numeric()
                    || (b.is_uppercase() && chars.get(i + 1).is_some_and(|n| n.is_lowercase()))
            });
        if starts {
            parts.push(String::new());
        }
        if let Some(part) = parts.last_mut() {
            part.push(*c);
        }
    }
    parts.retain(|p| !p.is_empty());
    parts
}

/// Whether a folder's name may name a project.
fn project_like(name: &str) -> bool {
    let joined = lower(&name_parts(name).concat());
    name.len() >= 3 && !name.starts_with('.') && !GENERIC.contains(&joined.as_str())
}

/// The name of the folder `dir` and, below the home folder, of each project-like folder between
/// them: ~/work/acme-group/ri gives ri and acme-group, not work.
pub fn project_dirs(home: &str, dir: &str) -> Vec<String> {
    let dir = Path::new(dir);
    let name = dir.file_name().map_or("/".into(), |n| n.to_string_lossy());
    let mut out = vec![name.into_owned()];
    let below = dir.strip_prefix(home).ok().filter(|_| !home.is_empty());
    let parents = below.and_then(Path::parent).into_iter();
    for part in parents.flat_map(Path::components) {
        if let Component::Normal(part) = part {
            let part = part.to_string_lossy().into_owned();
            if project_like(&part) && !out.contains(&part) {
                out.push(part);
            }
        }
    }
    out
}

fn longest_first(names: &[String]) -> Vec<&str> {
    let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
    names.sort_by_key(|n| Reverse(n.len()));
    names
}

impl Scrubber {
    /// The text with every private item replaced.
    pub fn scrub(&self, s: &str) -> String {
        let mut text: Text = s.chars().filter(|c| *c != '\0').collect();
        let t = &mut text;
        let marks = &mut Marks::default();
        let hosts = host_names(&self.hosts);
        secrets(t, marks);
        replace(t, URL, |m| scrub_url(&m.get(0), &hosts, marks));
        replace(t, REMOTE, |m| {
            let remote = m.get(0);
            // Marked even when it stays: the e-mail rule would take its start.
            let own = remote.contains(":BrainerVirus/youtrack-cli");
            marks.add(if own { &remote } else { "<remote>" })
        });
        replace(t, QUERY, |_| format!("?{}", marks.add("<query>")));
        replace(t, EMAIL, |_| marks.add("<user>"));
        self.homes(t, marks);
        self.folders(t, marks);
        for h in &hosts {
            let mark = marks.add(&h.placeholder);
            if h.word {
                replace_word(t, &h.name, &mark);
            } else {
                replace_fold(t, &h.name, &mark);
            }
        }
        replace(t, CLOUD, |_| marks.add("<host>"));
        for pattern in [
            r"\b[0-9]{1,3}(\.[0-9]{1,3}){3}\b",
            r"[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*",
        ] {
            replace(t, pattern, |m| {
                let found = m.get(0);
                let address = found.trim_matches(['.', ':']);
                if address.len() >= 3 && address.parse::<IpAddr>().is_ok() {
                    return found.replacen(address, &marks.add("<ip>"), 1);
                }
                found
            });
        }
        for p in longest_first(&self.people) {
            if is_name(p.trim()) {
                replace_word(t, p.trim(), &marks.add("<user>"));
            }
        }
        if is_name(&self.machine) {
            // Its first label with any domain after it, then the whole name, for a label too short
            // to go by itself.
            let label = self.machine.split('.').next().unwrap_or_default();
            if is_name(label) {
                let core = literal(label) + r"(?:\.[A-Za-z0-9-]*[A-Za-z0-9])*";
                replace_between(t, "(?i)", &core, &marks.add("<machine>"));
            }
            replace_word(t, &self.machine, &marks.add("<machine>"));
        }
        self.issues(t, marks);
        let mut out: String = text.into_iter().collect();
        for (i, placeholder) in marks.0.iter().enumerate().rev() {
            out = out.replace(&format!("\0{i}\0"), placeholder);
        }
        out
    }

    fn homes(&self, t: &mut Text, marks: &mut Marks) {
        for form in home_forms(&self.home) {
            if form.contains(['/', '\\']) {
                replace_fold(t, &form, "~");
                continue;
            }
            let form = literal(&form);
            let pattern = format!("(?i){form}(-[A-Za-z0-9._-]*)?([^A-Za-z0-9._-]|$)");
            replace(t, &pattern, |m| mangled_tail(&m.get(1), marks) + &m.get(2));
        }
        replace(t, HOMES, |_| "~".into());
        replace(t, MANGLED, |m| m.get(1) + &mangled_tail(&m.get(2), marks));
    }

    /// Paths that hold a folder's name, then the name itself in any case and spelling.
    fn folders(&self, t: &mut Text, marks: &mut Marks) {
        for dir in self.dirs.iter().filter(|d| d.len() >= 3) {
            let dir = lower(dir);
            replace(t, r#"[^\s"'`()<>\[\]{},;]+"#, |m| {
                let word = m.get(0);
                let low = lower(&word);
                let path = word.contains(['/', '\\']) || word.starts_with('-');
                if path && low.contains(&dir) && !low.contains("brainervirus/youtrack-cli") {
                    return marks.add("<path>");
                }
                word
            });
        }
        for dir in longest_first(&self.dirs) {
            if !project_like(dir) {
                continue;
            }
            let parts: Vec<String> = name_parts(dir).iter().map(|p| literal(p)).collect();
            let core = parts.join("[-_. ]?");
            let pattern = format!(r"(?i)(^|[^\p{{L}}\p{{N}}]){core}($|[^\p{{L}}\p{{N}}])");
            let mark = marks.add("<path>");
            while replace(t, &pattern, |m| m.get(1) + &mark + &m.get(2)) {}
        }
    }

    /// Issue IDs, whose projects become known, then the projects' short names.
    fn issues(&self, t: &mut Text, marks: &mut Marks) {
        let mut projects = self.projects.clone();
        replace(t, ISSUE_ID, |m| {
            let key = m.get(1);
            if !projects.iter().any(|p| same_text(p, &key)) {
                if NOT_ISSUE.contains(&lower(&key).as_str()) {
                    return m.get(0);
                }
                projects.push(key);
            }
            marks.add("<PROJ-N>")
        });
        for p in longest_first(&projects) {
            if !has_letter(p) || p.len() < 2 {
                continue;
            }
            // A two-letter key in lower case reads as a word (it, on).
            let flags = if p.len() == 2 { "" } else { "(?i)" };
            replace_between(t, flags, &literal(p), &marks.add("<PROJ>"));
        }
    }
}

fn secrets(t: &mut Text, marks: &mut Marks) {
    replace(t, r"\bperm[:-][A-Za-z0-9+/=._:-]+", |_| {
        marks.add("<token>")
    });
    replace(t, r"(?i)\b(bearer|basic)\s+[A-Za-z0-9+/=._~-]+", |m| {
        format!("{} {}", m.get(1), marks.add("<token>"))
    });
    replace(t, SECRET, |m| {
        let value = lower(&m.get(3));
        if NOT_SECRET.contains(&value.as_str()) {
            return m.get(0);
        }
        m.get(1) + &m.get(2) + &marks.add("<secret>")
    });
    replace(t, r"[A-Za-z0-9_+=-]{32,}", |m| {
        let run = m.get(0);
        if has_letter(&run) && run.contains(|c: char| c.is_ascii_digit()) {
            return marks.add("<secret>");
        }
        run
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn check(s: &Scrubber, rows: &[(&str, &str)]) {
        for (text, want) in rows {
            assert_eq!(s.scrub(text), *want, "{text}");
        }
    }

    // Both tables are those of pkg/cmd/feedback/scrub_test.go.
    #[test]
    fn given_private_names_it_replaces_each_by_its_placeholder() {
        let s = Scrubber {
            home: "/home/jperez".into(),
            hosts: names(&[
                "https://acme.youtrack.cloud",
                "acme.youtrack.cloud",
                "https://tools.example.org/youtrack",
                "tools.example.org/youtrack",
            ]),
            people: names(&["jperez", "Juana Pérez", "jdoe", "John Doe"]),
            machine: "jp-thinkpad.corp.example.org".into(),
            projects: names(&["KRN", "OPS"]),
            dirs: names(&["orbit-ops-app"]),
        };
        let rows = [
            (
                "https://acme.youtrack.cloud/issue/APP-123?tab=comments",
                "https://<host-1>/issue/<PROJ-N>?<query>",
            ),
            (
                "see https://tools.example.org/youtrack/api/issues?fields=id,summary.",
                "see https://<host-2>/youtrack/api/issues?<query>.",
            ),
            (
                "ytrack: issue KRN-42 not found on acme.youtrack.cloud (or you cannot see it)",
                "ytrack: issue <PROJ-N> not found on <host-1> (or you cannot see it)",
            ),
            (
                "cannot reach https://acme.youtrack.cloud:8443: refused",
                "cannot reach <url> refused",
            ),
            ("ssh://git@acme.example:team/app.git", "<url>"),
            ("the acme instance", "the <host-1> instance"),
            (
                "tools.example.org/youtrack chosen as the default host",
                "<host-2> chosen as the default host",
            ),
            (
                "https://tools.example.org/youtrack or TOOLS.example.org/youtrack",
                "https://<host-2>/youtrack or <host-2>",
            ),
            (
                "other.youtrack.cloud and x.myjetbrains.com",
                "<host> and <host>",
            ),
            (
                "proxy https://proxy.internal:8080/a?b=c failed",
                "proxy <url> failed",
            ),
            (
                "https://github.com/BrainerVirus/youtrack-cli/issues/12?x=1",
                "https://github.com/BrainerVirus/youtrack-cli/issues/12?<query>",
            ),
            (
                "Authorization: Bearer perm:am9obg==.NDYtMQ==.aBcDeFgHiJkLmNoPqRsTuV",
                "Authorization: Bearer <token>",
            ),
            (
                "token perm-am9obg==.dGVzdA==.s3cr3tT0k3nValue leaked",
                "token <token> leaked",
            ),
            (r#"password: "hunter2""#, r#"password: "<secret>""#),
            (
                "password: hunter and TOKEN=Get2",
                "password: <secret> and TOKEN=<secret>",
            ),
            (
                "with the token: GET /api/issues and GET /api/users",
                "with the token: GET /api/issues and GET /api/users",
            ),
            (
                "secret: none, password=null, token: Bearer, api_key: required",
                "secret: none, password=null, token: Bearer, api_key: required",
            ),
            ("key 3f9a7c1e5b2d4a6c8e0f1a3b5c7d9e1f2a4b", "key <secret>"),
            (
                "/home/jperez/work/example-corp/app",
                "~/work/example-corp/app",
            ),
            (
                "logged in as jdoe (John Doe), assigned to Juana Pérez",
                "logged in as <user> (<user>), assigned to <user>",
            ),
            ("jdoesnt", "jdoesnt"),
            ("mail juana.perez@example-corp.com now", "mail <user> now"),
            (
                "on jp-thinkpad and jp-thinkpad.corp.example.org",
                "on <machine> and <machine>",
            ),
            (
                "project: KRN and OPS #Unresolved",
                "project: <PROJ> and <PROJ> #Unresolved",
            ),
            ("APP-1 is in APP", "<PROJ-N> is in <PROJ>"),
            ("KRNL and OPSEC", "KRNL and OPSEC"),
            ("user jdoe user", "user <user> user"),
            (
                "origin git@gitlab.example-corp.com:team/web-app.git (fetch)",
                "origin <remote> (fetch)",
            ),
            ("token@10.0.0.5:8080", "token@<ip>:8080"),
            (
                "git@github.com:BrainerVirus/youtrack-cli.git",
                "git@github.com:BrainerVirus/youtrack-cli.git",
            ),
            ("/HOME/JPEREZ/.config/ytrack", "~/.config/ytrack"),
            (
                "~/.claude/projects/-home-jperez-work-app/x.jsonl",
                "~/.claude/projects/~-<path>/x.jsonl",
            ),
            (
                r#"C:\Users\Juana\AppData\Local\ytrack"#,
                r#"~\AppData\Local\ytrack"#,
            ),
            ("/Users/someone/src", "~/src"),
            ("JPEREZ and Jperez", "<user> and <user>"),
            ("JP-THINKPAD", "<machine>"),
            (
                "dial tcp [2001:db8::1]:443 and fe80::1ff:fe23:4567:890a failed",
                "dial tcp [<ip>]:443 and <ip> failed",
            ),
            (
                "dial tcp 192.0.2.10:9000: refused",
                "dial tcp <ip>:9000: refused",
            ),
            ("at 14:57:01 on 2026-12-10", "at 14:57:01 on 2026-12-10"),
            (
                r#"D:\src\orbit-ops-app\main.go and /mnt/c/orbit-ops-app/x"#,
                "<path> and <path>",
            ),
            ("orbit-ops-app and OrbitOpsApp", "<path> and <path>"),
        ];
        check(&s, &rows);
        let s = Scrubber {
            people: names(&["user"]),
            projects: names(&["PROJ", "N"]),
            ..Scrubber::default()
        };
        check(&s, &[("user PROJ-1 PROJ", "<user> <PROJ-N> <PROJ>")]);
    }

    #[test]
    fn given_letters_with_more_than_two_cases_it_finds_the_names_in_all() {
        let s = Scrubber {
            home: "/home/jperez".into(),
            hosts: names(&["https://tools.example.org/youtrack"]),
            people: names(&["Οδυσσεύς", "ǅemal", "Kim"]),
            machine: String::new(),
            projects: vec![],
            dirs: names(&["ΟΔΟΣ-site", "OrbitOpsApp"]),
        };
        check(
            &s,
            &[
                ("ΟΔΥΣΣΕΎΣ or οδυσσεύσ", "<user> or <user>"),
                ("ǄEMAL, ǆemal", "<user>, <user>"),
                ("\u{212A}im", "<user>"),
                ("/srv/οδοσ-SITE2/x", "<path>"),
                ("OrbitOpſApp", "<path>"),
                ("ß-home-jperez-work-secret", "ß~-<path>"),
                ("ﬁ-Users-other-work-secret", "ﬁ~-<path>"),
                ("paſsword: hunter2", "paſsword: <secret>"),
            ],
        );
    }

    #[test]
    fn given_the_leaks_a_review_found_none_is_left() {
        let s = Scrubber {
            home: "/home/alex".into(),
            hosts: names(&[
                "https://tools.example.org/youtrack",
                "tools.example.org/youtrack",
                "https://acme.youtrack.cloud",
                "acme.youtrack.cloud",
            ]),
            people: names(&["alex", "Alex Example"]),
            machine: "box".into(),
            projects: names(&["NSR"]),
            dirs: names(&["acme-secret-proj"]),
        };
        let rows = [
            ("mail jose@acme.com now", "mail <user> now"),
            ("mail jose.garcía@empresa.es now", "mail <user> now"),
            ("mail José@Ácme.com now", "mail <user> now"),
            ("mail ÁLVARO@Ñandú.com now", "mail <user> now"),
            ("mail Ünal.Öz@sub.example.com now", "mail <user> now"),
            ("JOSE@ACME.COM", "<user>"),
            ("ops@tools.example.org", "<user>"),
            ("check@203.0.113.7:8080", "check@<ip>:8080"),
            ("-home-alex-Documents-projects-work-acme-ri", "~-<path>"),
            (
                "~/.claude/projects/-home-alex-work-app/x.jsonl",
                "~/.claude/projects/~-<path>/x.jsonl",
            ),
            ("in -home-sam-src-acme-site today", "in ~-<path> today"),
            ("-Users-sam-dev-shop", "~-<path>"),
            (
                "go-home-early and -homework-",
                "go-home-early and -homework-",
            ),
            ("AcmeSecretProj broke", "<path> broke"),
            ("acmesecretproj", "<path>"),
            ("ACME_SECRET_PROJ=1", "<path>=1"),
            ("in acme-secret-proj.", "in <path>."),
            ("see nsr-41", "see <PROJ-N>"),
            ("project: nsr", "project: <PROJ>"),
            ("Zq2-5 is in zq2", "<PROJ-N> is in <PROJ>"),
            (
                "utf-8, sha-256, x86-64, rfc-3339",
                "utf-8, sha-256, x86-64, rfc-3339",
            ),
            ("sent ?foo=bar&user=jdoe to it", "sent ?<query> to it"),
            ("why? it=fine", "why? it=fine"),
            (
                "ssh://deploy:hunter2@git.example.org/team/app.git",
                "<remote>",
            ),
            ("https://deploy@tools.example.org/youtrack/issues", "<url>"),
            ("git://git.example.org/team/app.git", "<url>"),
            ("on box.corp.example now", "on <machine> now"),
            ("on box.", "on <machine>."),
        ];
        check(&s, &rows);
    }

    #[test]
    fn given_a_folder_name_every_spelling_goes_and_longer_names_stay() {
        let spellings = [
            "AcmeSecretProj",
            "acmesecretproj",
            "ACME_SECRET_PROJ",
            "acme-secret-proj",
            "acme.secret.proj",
            "Acme Secret Proj",
        ];
        for dir in [
            "acme-secret-proj",
            "AcmeSecretProj",
            "ACME_SECRET_PROJ",
            "acme.secret.proj",
        ] {
            let s = Scrubber {
                dirs: names(&[dir]),
                ..Scrubber::default()
            };
            for text in spellings {
                assert_eq!(
                    s.scrub(&format!("x {text} y")),
                    "x <path> y",
                    "{dir}: {text}"
                );
            }
            for text in [
                "acme-secret-project",
                "acmesecretprojects",
                "acme-secret-proj2",
            ] {
                assert_eq!(s.scrub(text), text, "{dir}");
            }
        }
    }

    #[test]
    fn given_ytrack_s_own_folder_its_name_stays() {
        let s = Scrubber {
            dirs: names(&["youtrack-cli"]),
            ..Scrubber::default()
        };
        let text = "https://github.com/BrainerVirus/youtrack-cli/issues and youtrack-cli";
        check(&s, &[(text, text)]);
    }

    #[test]
    fn given_a_windows_home_its_mangled_form_takes_its_tail() {
        let s = Scrubber {
            home: r"C:\Users\alex".into(),
            ..Scrubber::default()
        };
        check(&s, &[("C--Users-alex-src-acme-site", "~-<path>")]);
    }

    #[test]
    fn given_a_folder_it_names_it_and_its_project_like_parents() {
        for (dir, want) in [
            (
                "/home/alex/Documents/projects/work/acme-group/ri",
                &["ri", "acme-group"][..],
            ),
            (
                "/home/alex/src/AcmeSecretProj/cmd/server",
                &["server", "AcmeSecretProj"],
            ),
            ("/home/alex/.config/acme-tool", &["acme-tool"]),
            ("/srv/acme-ops/app", &["app"]),
            ("/home/alex", &["alex"]),
        ] {
            assert_eq!(project_dirs("/home/alex", dir), want, "{dir}");
        }
    }
}
