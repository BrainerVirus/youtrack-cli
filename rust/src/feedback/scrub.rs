//! Removes private data from text bound for a public issue: work data never leaves the machine.
//!
//! Each rule replaces what it finds with a placeholder. In order: tokens and secret-like strings,
//! URLs, git remotes, query strings, e-mail addresses, the home folder in every spelling, the project
//! folder's names, known YouTrack hosts, IP addresses, people, this machine's name, other servers,
//! issue IDs and project short names. The order matters: an e-mail address goes whole, before a host in it.
//!
//! It cannot recognize what it does not know: names of other people and of saved searches stay, so
//! the preview must be read.

mod hosts;

use std::cmp::Reverse;
use std::net::IpAddr;
use std::path::{Component, Path};

use crate::fold::{lower, same_text};
use crate::http::{Url, unescape};
use crate::jq::Regex;
use crate::unicode;
use hosts::scrub_hosts;

const ISSUE_ID: &str = r"(?i)\b([A-Z][A-Z0-9_]+)-[0-9]+\b";
const CLOUD: &str = r"(?i)\b[a-z0-9][a-z0-9-]*\.(youtrack\.cloud|myjetbrains\.com)\b";
/// A permanent token, also right after other text, or a token of GitHub, GitLab, Slack, AWS and other
/// services, or a JSON web token.
const TOKEN: &str = r"(?i:perm)[:-][A-Za-z0-9+/=._:-]+|\b(?:gh[opsur]_|github_pat_|glpat-|xox[abeprs]-|AKIA|eyJ|[srp]k_(?:live|test)_|whsec_|dop_v1_|shp(?:at|ss)_|xapp-|gl(?:rt|dt|cbt|ptt)-|lin_api_)[A-Za-z0-9_.-]{10,}|\b(?:sk-|npm_|hf_|pypi-|SG\.|ya29\.|AIza|ATATT)[A-Za-z0-9_.=-]{30,}";
/// A key that ends in one of these words (my_token, AWS_SECRET_ACCESS_KEY) or, right before =, has
/// more after it (TOKEN_PROD=x), what separates it from its value, and the value: all of it when it
/// is in quotes.
const SECRET: &str = concat!(
    r#"(?i)((?:token|password|passwd|passphrase|secret|[_-]pass|[_-]pwd|(?:api|access|private|secret)[_-]?key)[0-9]*)"#,
    r#"((?:\\?["'])?\s*(?::=|=>|={1,3}|:)\s*|[_-][A-Za-z0-9_-]+=)"#,
    r#"(?:("[^"\n]+"|'[^'\n]+')|((?:\\?["'])?)([^\s"',&]+(?:,[^\s"',&]+)*))"#
);
/// The start of a key or certificate with the lines after it, and its end.
const PEM: &str = r#"-----BEGIN [A-Z0-9 ]+-----(?:(?:\s|\\n)+[A-Za-z0-9+/=]{16,})*"#;
const PEM_END: &str = "-----END [A-Z0-9 ]+-----";
/// The start of words that say how a token is written.
const ENCODING: &str = "(?i)^(?:utf-?[0-9]+|base[0-9]+|sha-?[0-9]+|md5|rs[0-9]+|hs[0-9]+|es[0-9]+|x509|oauth2)(?:[^A-Za-z0-9]|$)";
/// A line of one.
const BASE64: &str = r#"[A-Za-z0-9+/]{60,}={0,2}"#;
// What headers, command lines and sentences hold: the words before, then the secret.
const COOKIE: &str = r#"(?i)\b((?:set-)?cookie["']?\s*:\s*["']?)([^\s"'=;]+=[^\n"']*)"#;
const SESSION: &str = r#"(?i)\b([a-z_]*sess(?:ion)?_?id=)([^\s;"'&,\x00]+)"#;
const AUTH: &str = r#"(?i)\b((?:proxy-)?authorization["']?\s*[:=]\s*["']?)((?:token|key|api-?key|digest|negotiate|ntlm|oauth|hawk)\s+)?([^\s"',\x00]+)"#;
const LOGIN: &str =
    r#"(^|\s)(-[uU]\s*|--(?:proxy-)?user(?:=|\s+))(["']?)([^\s"':\x00]+):([^\s"'\x00]+)"#;
const FLAG: &str = r#"(?i)(\B--?(?:[a-z0-9]+-)*(?:password|passwd|passphrase|pass|token|secret|(?:api|access|private|secret)-?key)[ \t]+["']?)([A-Za-z0-9_+/=.@!#%^*$][^\s"'\x00]*)"#;
const SAID: &str = r#"(?i)\b((?:password|passphrase|passwd|pwd|token|secret|contraseña|clave|senha)[ \t]+(?:is|was|es|era|é)[ \t]*:?[ \t]*["'`]?)([^\s"'`\x00]{6,})"#;
const NETRC: &str = r#"(?i)\b(login\s+)([^\s\x00]+)(\s+password\s+)([^\s\x00]+)"#;
/// The end of a name that is a number, not a secret: max_token_count=4096.
const COUNTS: [&str; 10] = [
    "count", "limit", "length", "len", "size", "ttl", "timeout", "age", "max", "min",
];
/// Brackets are part of it only around an IPv6 address.
const URL: &str = r#"\b[A-Za-z][A-Za-z0-9+.-]*://(?:(?:[^\s"'<>()\[\]{}`/]*@)?\[[0-9A-Fa-f.]*:[^\s"'<>()\[\]{}`]*\][^\s"'<>()\[\]{}`]*|[^\s"'<>()\[\]{}`]+)"#;
const QUERY: &str = r#"\?[A-Za-z0-9_.%~+\[\]-]+=[^\s"'<>()`]*"#;
/// It ends in a label that starts with a letter: user@192.0.2.1 is an address, not an e-mail.
const EMAIL: &str = r"[\p{L}\p{N}._%+-]+@[\p{L}\p{N}-]+(\.[\p{L}\p{N}-]+)*\.\p{L}[\p{L}\p{N}-]*";
/// user@host:path with a / or .git, so a check id such as token@host:8080 is not one.
const REMOTE: &str = r"\b[A-Za-z0-9._-]+@[A-Za-z0-9.-]+:([A-Za-z0-9._~-]+/[A-Za-z0-9._~/-]+|[A-Za-z0-9._~-]+\.git\b)";
/// Any user's home folder made into one name, with what follows: -home-x-…, C--Users-x-….
const MANGLED: &str =
    r"(?i)(^|[^A-Za-z0-9-])(?:[a-z]-)?-(?:home|Users)-[A-Za-z0-9._]+(-[A-Za-z0-9._-]*)?";
/// One after a letter, digit or dash, where a word such as go-home-early may be meant: a usual
/// folder must follow the name.
const GLUED_HOME: &str = concat!(
    r"([A-Za-z0-9-])(?:[A-Z]-)?-(?:home|Users)-[A-Za-z0-9._]+(?:-[A-Za-z0-9._]+)?--?",
    r"(?:(?i:documents|desktop|downloads|projects?|repos?|src|source|code|dev|git|github|gitlab|workspaces?|appdata|library|config)\b|work-)[A-Za-z0-9._-]*"
);
/// With the letter before and after it.
const IPV6: &str = r"([G-Zg-z_]?)([0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*)([G-Zg-z_]?)";
const HOMES: &str = r#"(?i)(/home/|/Users/|\b[A-Z]:[\\/]Users[\\/])[^/\\\s"'`]+"#;

/// Values after "token:" and the like that are prose or settings, never a credential.
const NOT_SECRET: [&str; 29] = [
    "get",
    "post",
    "put",
    "patch",
    "delete",
    "head",
    "options",
    "bearer",
    "basic",
    "true",
    "false",
    "null",
    "nil",
    "none",
    "empty",
    "unset",
    "missing",
    "invalid",
    "expired",
    "required",
    "no",
    "not",
    "rejected",
    "revoked",
    "denied",
    "unknown",
    "failed",
    "malformed",
    "wrong",
];

/// They follow "basic" and "bearer" in prose.
const AUTH_WORDS: &str = "auth authentication authorization token tokens header headers scheme \
    credentials login usage example examples";

/// They follow "--token" in a sentence about it.
const PROSE: &str = "flag flags option options argument arguments parameter value values is are was were and or in to of on for from with does did do has have when then but as at by it not no if";

/// Words, commands, units and file extensions of two letters. A project's short name of two letters
/// that is one of them goes only as the project writes it (IT, not it).
const SHORT_WORDS: &str = "\
    ah al am an as at be by de do eh el en es go ha he hi if in is it la le lo me mi my ni no of oh ok \
    on or os se si so su te to tu un up us va ve vs we ya yo \
    ad ai bz cc cd ci cp cs db dd ds eq fd fn fs gb gh gt gz hs id io ip jq js kb kt lf ln ls lt mb md \
    ml mm ms mv nb ne nl ns pc pl pr ps py qa rb rc rm rs rx sh so tb ts tx tz ui vb vi vm vt wc xz eg \
    ie pt h1 h2 h3 k8 s3 u8 v1 v2 v3 v4";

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
    replace_glued(text, &format!("(?i){}", literal(old)), new, false);
}

/// Whether `list`, words between blanks, has the word.
fn listed(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

fn cased(c: char) -> bool {
    unicode::upper(c) || unicode::lower(c)
}

/// Replaces `core` where it stands next to a letter outside ASCII that is likely another word's:
/// the writing has no case (的Kim), the case changes there (éKim), or the name has six characters
/// or more. A short one in the same case stays: Ana ends "mañana". `under` is whether _ separates
/// words too.
fn replace_glued(text: &mut Text, core: &str, new: &str, under: bool) {
    let Ok(re) = Regex::new(core) else {
        text.clear();
        return;
    };
    let mut out = Text::new();
    let (mut at, mut kept) = (0, 0);
    while let Some((start, end)) = re.find(text, at).and_then(|m| m[0]) {
        if !stands_alone(text, start, end, under) {
            at = start + 1;
            continue;
        }
        out.extend(&text[kept..start]);
        out.extend(new.chars());
        (at, kept) = (end, end);
    }
    if kept > 0 {
        out.extend(&text[kept..]);
        *text = out;
    }
}

/// Whether no word goes on across either end of `text[start..end]`.
fn stands_alone(text: &[char], start: usize, end: usize, under: bool) -> bool {
    let name = &text[start..end];
    let long = name.len() >= 6;
    let (first, last) = (name[0], name[name.len() - 1]);
    let second = name[1.min(name.len() - 1)];
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_' && !under;
    let before = start.checked_sub(1).map(|i| text[i]);
    let starts = before.is_none_or(|c| {
        if c.is_ascii() {
            return !part(c);
        }
        let split = unicode::upper(first) && (unicode::lower(c) || unicode::lower(second));
        long || !cased(c) || !cased(first) || split
    });
    let ends = text.get(end).is_none_or(|&c| {
        if c.is_ascii() {
            return !part(c);
        }
        long || !cased(c) || !cased(last) || unicode::lower(last) != unicode::lower(c)
    });
    starts && ends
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

/// Whether what looks like an IPv6 address is part of a path in code: the d::f of std::fs.
fn in_code(before: &str, s: &str, after: &str) -> bool {
    !before.is_empty() && (!s.starts_with(':') || s.starts_with("::"))
        || !after.is_empty() && !s.ends_with(':')
        || !s.contains(|c: char| c.is_ascii_digit())
}

fn has_letter(s: &str) -> bool {
    s.chars().any(unicode::letter)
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
        if !unicode::letter(*c) && !unicode::digit(*c) {
            parts.push(String::new());
            continue;
        }
        let before = i.checked_sub(1).map(|b| chars[b]);
        let starts = unicode::upper(*c)
            && before.is_some_and(|b| {
                unicode::lower(b)
                    || unicode::digit(b)
                    || (unicode::upper(b) && chars.get(i + 1).is_some_and(|n| unicode::lower(*n)))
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
        let mut address = |found: String| {
            let address = found.trim_matches(['.', ':']);
            if address.len() >= 3 && address.parse::<IpAddr>().is_ok() {
                return found.replacen(address, &marks.add("<ip>"), 1);
            }
            found
        };
        replace(t, r"\b[0-9]{1,3}(\.[0-9]{1,3}){3}\b", |m| address(m.get(0)));
        replace(t, IPV6, |m| {
            let (before, found, after) = (m.get(1), m.get(2), m.get(3));
            if in_code(&before, &found, &after) {
                return m.get(0);
            }
            before + &address(found) + &after
        });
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
                replace_glued(t, &format!("(?i){core}"), &marks.add("<machine>"), false);
            }
            replace_word(t, &self.machine, &marks.add("<machine>"));
        }
        scrub_hosts(t, marks);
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
        replace(t, HOMES, |m| match m.get(0) {
            // YouTrack's API: /api/users/me.
            me if me == "/users/me" => me,
            _ => "~".into(),
        });
        replace(t, MANGLED, |m| m.get(1) + &mangled_tail(&m.get(2), marks));
        replace(t, GLUED_HOME, |m| m.get(1) + "~-" + &marks.add("<path>"));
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
            replace_glued(t, &format!("(?i){core}"), &mark, true);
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
            let word = p.len() == 2 && listed(SHORT_WORDS, &lower(p));
            let flags = if word { "" } else { "(?i)" };
            let mark = marks.add("<PROJ>");
            replace_between(t, flags, &literal(p), &mark);
            replace_glued(t, &format!("{flags}{}", literal(p)), &mark, false);
        }
    }
}

/// Replaces keys and certificates, from BEGIN to END, or as far as the encoded lines go when one was
/// cut off.
fn keys(t: &mut Text, marks: &mut Marks) {
    let (Ok(begin), Ok(end)) = (Regex::new(PEM), Regex::new(PEM_END)) else {
        t.clear();
        return;
    };
    let mut out = Text::new();
    let (mut at, mut ends) = (0, true);
    while let Some((start, mut stop)) = begin.find(t, at).and_then(|m| m[0]) {
        if ends {
            // Asked only until there is none: a text may have many starts.
            match end.find(t, start).and_then(|m| m[0]) {
                Some((_, last)) => stop = last,
                None => ends = false,
            }
        }
        out.extend(&t[at..start]);
        out.extend(marks.add("<secret>").chars());
        at = stop;
    }
    out.extend(&t[at..]);
    *t = out;
}

/// Replaces the secrets of headers, command lines and sentences, where no = or : right before one
/// tells it.
fn phrases(t: &mut Text, marks: &mut Marks) {
    let digit = |v: &str| v.contains(|c: char| c.is_ascii_digit());
    let digits = |v: &str| v.bytes().all(|b| b.is_ascii_digit());
    let plain = |v: &str| {
        let word = lower(v.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']));
        NOT_SECRET.contains(&word.as_str()) || listed(PROSE, &word)
    };
    replace(t, AUTH, |m| {
        let value = m.get(3);
        // "authorization: the request …"
        if plain(&value) || m.get(2).is_empty() && !digit(&value) && value.len() < 16 {
            return m.get(0);
        }
        m.get(1) + &m.get(2) + &marks.add("<token>")
    });
    replace(t, SESSION, |m| {
        if plain(&m.get(2)) {
            return m.get(0);
        }
        m.get(1) + &marks.add("<secret>")
    });
    replace(t, LOGIN, |m| {
        // docker run -u 1000:1000
        if digits(&(m.get(4) + &m.get(5))) {
            return m.get(0);
        }
        let user = marks.add("<user>");
        m.get(1) + &m.get(2) + &m.get(3) + &user + ":" + &marks.add("<secret>")
    });
    replace(t, FLAG, |m| {
        if plain(&m.get(2)) || lower(&m.get(1)).starts_with("--with-token") {
            return m.get(0);
        }
        m.get(1) + &marks.add("<secret>")
    });
    replace(t, SAID, |m| {
        let value: Text = m.get(2).chars().collect();
        let encoding = Regex::new(ENCODING).is_ok_and(|re| re.find(&value, 0).is_some());
        if !digit(&m.get(2)) || !has_letter(&m.get(2)) || encoding {
            return m.get(0);
        }
        m.get(1) + &marks.add("<secret>")
    });
    replace(t, NETRC, |m| {
        if !digit(&m.get(4)) {
            return m.get(0);
        }
        let user = marks.add("<user>");
        m.get(1) + &user + &m.get(3) + &marks.add("<secret>")
    });
}

fn secrets(t: &mut Text, marks: &mut Marks) {
    keys(t, marks);
    replace(t, COOKIE, |m| m.get(1) + &marks.add("<secret>"));
    replace(t, TOKEN, |_| marks.add("<token>"));
    replace(t, r"(?i)\b(bearer|basic)\s+([A-Za-z0-9+/=._~-]+)", |m| {
        if listed(AUTH_WORDS, &lower(&m.get(2))) {
            return m.get(0);
        }
        format!("{} {}", m.get(1), marks.add("<token>"))
    });
    phrases(t, marks);
    replace(t, SECRET, |m| {
        let quoted = m.get(3);
        let (quote, value, end) = match quoted.chars().next() {
            Some(q) => (q.to_string(), quoted[1..quoted.len() - 1].into(), q.into()),
            None => (m.get(4), m.get(5), String::new()),
        };
        let word = lower(value.trim_end_matches(['.', ';', ':', '!', '?', ')']));
        // Token::parse and token == "" are code.
        let path = m.get(2).ends_with(':')
            && quote.is_empty()
            && value.strip_prefix(':').is_some_and(|v| {
                v.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && !v.contains('=')
            });
        // A count: TOKEN_LENGTH=64, max_token_count=4096.
        let name = lower(&m.get(2));
        let last = name.trim_end_matches('=').rsplit(['_', '-']).next();
        let counts = last.is_some_and(|w| {
            COUNTS
                .iter()
                .any(|c| w.strip_suffix('s').unwrap_or(w) == *c)
        });
        let count = name.starts_with(['_', '-'])
            && (counts || (1..=3).contains(&value.len()))
            && value.bytes().all(|b| b.is_ascii_digit());
        let equals = quote.is_empty() && value.bytes().all(|b| matches!(b, b'=' | b'>'));
        if NOT_SECRET.contains(&word.as_str()) || path || equals || count {
            return m.get(0);
        }
        m.get(1) + &m.get(2) + &quote + &marks.add("<secret>") + &end
    });
    replace(t, r"[A-Za-z0-9_+=-]{32,}", |m| {
        let run = m.get(0);
        if has_letter(&run) && run.contains(|c: char| c.is_ascii_digit()) {
            return marks.add("<secret>");
        }
        run
    });
    replace(t, BASE64, |m| {
        let line = m.get(0);
        let has = |of: fn(&char) -> bool| line.chars().any(|c| of(&c));
        // The short names of a path are no key.
        let long = line.split('/').any(|part| part.len() >= 20);
        if long
            && has(char::is_ascii_digit)
            && has(char::is_ascii_lowercase)
            && has(char::is_ascii_uppercase)
        {
            return marks.add("<secret>");
        }
        line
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
    fn given_a_machine_whose_first_label_is_short_it_hides_the_whole_name() {
        let s = Scrubber {
            home: String::new(),
            hosts: vec![],
            people: vec![],
            machine: "pc.corp.example".into(),
            projects: vec![],
            dirs: vec![],
        };
        check(
            &s,
            &[
                ("on PC.corp.example now", "on <machine> now"),
                ("a pc.", "a pc."),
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

    /// Both tables below are those of pkg/cmd/feedback/forms_test.go.
    fn forms() -> Scrubber {
        Scrubber {
            home: "/home/alex".into(),
            hosts: names(&[
                "https://acme.youtrack.cloud",
                "acme.youtrack.cloud",
                "http://[2001:db8::7]:80",
                "[2001:db8::7]:80",
            ]),
            people: names(&["alex", "Kim", "Ana", "Jordan Example"]),
            machine: "orbit-laptop".into(),
            projects: names(&["KRN", "ZQ", "IT"]),
            dirs: names(&["AcmeGroup"]),
        }
    }

    #[test]
    fn given_private_data_it_was_not_told_about_it_hides_it() {
        let rows = [
            ("my_token=abc", "my_token=<secret>"),
            ("YOUTRACK_TOKEN=abc", "YOUTRACK_TOKEN=<secret>"),
            ("db-password: x", "db-password: <secret>"),
            ("db_password: x", "db_password: <secret>"),
            ("accessToken: abc", "accessToken: <secret>"),
            (
                "AWS_SECRET_ACCESS_KEY=abc",
                "AWS_SECRET_ACCESS_KEY=<secret>",
            ),
            ("client_secret = 'a b c'", "client_secret = '<secret>'"),
            (
                r#"{"dbPassword":"correct horse, battery"}"#,
                r#"{"dbPassword":"<secret>"}"#,
            ),
            (r#"{\"token\":\"abc\"}"#, r#"{\"token\":\"<secret>"}"#),
            ("password2=abc", "password2=<secret>"),
            ("token := abc", "token := <secret>"),
            ("token => abc", "token => <secret>"),
            ("DB_PASS=abc", "DB_PASS=<secret>"),
            ("ssh_passphrase=abc", "ssh_passphrase=<secret>"),
            ("xperm:a.b.c", "x<token>"),
            ("PERM:am9obg==.x", "<token>"),
            ("my_perm-am9obg==.x", "my_<token>"),
            ("glpat-abcdefghij0123456789", "<token>"),
            ("internal.example", "<host>"),
            ("db.internal.example:5432", "<host>:5432"),
            ("on db.internal.example.", "on <host>."),
            ("gitlab.acme.com/team/secret-app", "<host>/<path>"),
            ("gitlab.acme.com:team/secret-app.git", "<host>:<path>"),
            ("wiki.empresa.cl and empresa.cl", "<host> and <host>"),
            ("nas.local, build.corp, ci.lan", "<host>, <host>, <host>"),
            (
                "dial tcp: lookup buildbox on 192.0.2.1:53: no such host",
                "dial tcp: lookup <host> on <ip>:53: no such host",
            ),
            (
                "dial tcp buildbox:9000: refused",
                "dial tcp <host>:9000: refused",
            ),
            (
                "host acme.io, server: files.acme",
                "host <host>, server: <host>",
            ),
            ("--host=buildbox", "--host=<host>"),
            ("proxy.zone.acme:3128", "<host>:3128"),
            ("src/db.internal.example/x", "src/<host>/<path>"),
            ("alex.internal.example", "<host>"),
            ("höst.internal.example", "<host>"),
            ("https://höst.example/secretpath", "<url>"),
            ("https://日本.example/secretpath", "<url>"),
            ("https://[::1]:80/secretpath", "<url>"),
            ("https://[fe80::1%25eth0]/secretpath?a=b", "<url>"),
            ("https://u:p@[::1]:80/secretpath", "<url>"),
            (
                "http://[2001:db8::7]:80/issue/KRN-1",
                "http://<host-2>/issue/<PROJ-N>",
            ),
            ("db.internal.example(primary)", "<host>(primary)"),
            ("TOKEN_PROD=abc", "TOKEN_PROD=<secret>"),
            ("api_key_prod=abc", "api_key_prod=<secret>"),
            ("password: a,b", "password: <secret>"),
            ("token::x_token=abc", "token:<secret>"),
            ("web.db.internal and db.internal", "<host> and <host>"),
            ("NO_PROXY=*.acme.org,.acme.com", "NO_PROXY=*.<host>,.<host>"),
            ("host db1.acme:80ª", "host <host>:80ª"),
            ("addr:fe80::1 and x", "addr:<ip> and x"),
            ("éAcmeGroup", "é<path>"),
            ("ÉAcmeGroup的", "É<path>的"),
            ("éacme-group", "é<path>"),
            ("ßKim", "ß<user>"),
            ("的kim的", "的<user>的"),
            ("ÉKim", "É<user>"),
            ("éAcme的", "é<host-1>的"),
            ("éOrbit-Laptop", "é<machine>"),
            ("x-home-sam-src-acme-site", "x~-<path>"),
            ("9-home-sam-src-acme-site", "9~-<path>"),
            ("x.-home-sam-acme-site", "x.~-<path>"),
            ("x_-Users-sam-acme-site", "x_~-<path>"),
            ("xC--Users-sam-Documents-acme", "x~-<path>"),
            ("éKRN, KRN的, krn的", "é<PROJ>, <PROJ>的, <PROJ>的"),
            ("KRNé", "<PROJ>é"),
            ("zq and Zq", "<PROJ> and <PROJ>"),
            ("的zq", "的<PROJ>"),
        ];
        check(&forms(), &rows);
    }

    #[test]
    fn given_harmless_technical_text_it_stays() {
        let s = forms();
        for text in [
            "ytrack issue list --json id,summary --limit 5",
            "ytrack auth login --with-token",
            "ytrack --host is ignored",
            "--dry-run and --yes",
            "git rebase --onto main",
            "cargo test --locked",
            "go test -race ./...",
            "make lint-workflows",
            "ytrack api /issues -X POST --paginate",
            "main.rs",
            "main.rs:42:7",
            "scrub.go:120",
            "config.yml",
            "hosts.yml:3",
            "docker-compose.local.yml",
            "~/.local/share/ytrack",
            "settings.local",
            "config.yml.example",
            ".env.example",
            "install.sh and install.ps1",
            "ytrack.exe",
            "Cargo.lock:12",
            "libssl.so.3",
            "feedback.test",
            "index.d.ts",
            "README.md:10",
            "server main.go:12",
            "host config.yml",
            "0.11.0",
            "1.2.3",
            "v0.10.1",
            "go1.27.1",
            "server 1.2.3",
            "ytrack 0.11.0 (release), linux/amd64",
            "took 1.5s",
            "HTTP/1.1 404",
            "12:30:45",
            "0.10.1..0.11.0",
            "github.com/BrainerVirus/youtrack-cli",
            "github.com/spf13/cobra.(*Command).execute",
            "golang.org/x/sys/unix",
            "gopkg.in/yaml.v3",
            "docs.rs/ureq",
            "crates.io",
            "std::fs::read",
            "Cache::add",
            "a::b",
            "Token::parse(x)",
            "os.Args",
            "http.Client.Do",
            "u.Host is empty",
            "strings.Builder",
            "res.data.at(0)",
            "internal/youtrack/transport",
            "serde_json::Value",
            "now.local()",
            "api.Example",
            "if token == \"\" {",
            "token => \"\"",
            "cannot reach /api/users/me",
            "offset: self.lexer.at",
            "let host = punycode(x)",
            "--with-token: no token on standard input",
            "api.github.com",
            "https://github.com/BrainerVirus/youtrack-cli/issues",
            "brainervirus.github.io/youtrack-cli",
            "www.jetbrains.com/help/youtrack",
            "*.youtrack.cloud",
            "raw.githubusercontent.com",
            "rekor.sigstore.dev",
            ".issue.summary",
            ".[] | .issue.summary",
            ".repo.org",
            ".items[0].name",
            ".token == null",
            "select(.state.name)",
            ".issue.fields.de",
            "default_host: none",
            "storage: keyring",
            "hosts.default.storage",
            "timeout: 30",
            "token-store: keyring",
            "TOKEN_LENGTH=64",
            "token rejected",
            "token: missing",
            "token: missing.",
            "the token: not found",
            "my_token: expired",
            "invalid token",
            "a password is required",
            "host not found",
            "server error: 500",
            "lookup failed: no such host",
            "dial tcp: connection refused",
            "basic usage",
            "basic auth failed",
            "Bearer token rejected",
            "localhost:8080",
            "dial tcp localhost:8080: refused",
            "exit status 1",
            "permission denied",
            "panic: runtime error: index out of range [3] with length 3",
            "go-home-early",
            "take-home-pay",
            "work-from-home-policy",
            "all-users-can-read",
            "mañana, campaña y banana",
            "MAÑANA",
            "élan",
            "it is on",
            "see e.g. the docs",
            "i.e. nothing",
            "node.js",
            "x86_64.rpm",
            "no TTY: use --yes",
        ] {
            assert_eq!(s.scrub(text), text);
        }
    }
}
