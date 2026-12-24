//! hosts.yml, config.yml, credentials.yml and the project cache, and which host and token a
//! command uses. Every file is one the Go build reads and writes too (docs/design/rust-port.md).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use idna::uts46::{AsciiDenyList, DnsLength, Hyphens, Uts46};
use saphyr::{AnnotatedMapping, LoadableYamlNode, MarkedYaml, Scalar, YamlData};
use serde::{Deserialize, Serialize};

use crate::fault::{Fault, Result, quoted, usage};
use crate::http::{Client, now_ms};
use crate::keyring;
use crate::output::{Io, rfc3339};

pub fn env(name: &str) -> String {
    env_os(name).to_string_lossy().into_owned()
}

/// A variable that names a folder, which need not be UTF-8.
pub fn env_os(name: &str) -> OsString {
    std::env::var_os(name).unwrap_or_default()
}

/// The file a word of the command line names, or the end of a word such as --body-file=x. Words are
/// handled as text; here one that is not UTF-8 gets its own bytes back.
pub fn named_file(path: &str) -> PathBuf {
    #[cfg(unix)]
    if path.contains(char::REPLACEMENT_CHARACTER) {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let mut found: Vec<Vec<u8>> = vec![];
        for word in std::env::args_os().skip(1) {
            let word = word.as_bytes();
            let end = (0..word.len()).find(|&i| String::from_utf8_lossy(&word[i..]) == path);
            found.extend(end.map(|i| word[i..].to_vec()));
        }
        found.dedup();
        // Two names that read the same: rather none than the wrong one.
        if let ([_], Some(name)) = (&found[..], found.first()) {
            return OsString::from_vec(name.clone()).into();
        }
    }
    path.into()
}

/// Characters that stand for the bytes 0x80 to 0xFF of a text that is not UTF-8, such as a folder's
/// name in a path rule. They are for private use, and one that is really in a text is taken apart
/// into its bytes, so every text comes back as it was.
const BYTES: std::ops::RangeInclusive<char> = '\u{10f780}'..='\u{10f7ff}';

/// Text from a file or the system that may not be UTF-8. `to_bytes` is the way back, and `shown`
/// what to print.
fn from_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let stand_ins = |bytes: &[u8], out: &mut String| {
        out.extend(
            bytes
                .iter()
                .filter_map(|b| char::from_u32(0x10_f700 + u32::from(*b))),
        );
    };
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            if BYTES.contains(&c) {
                stand_ins(c.encode_utf8(&mut [0; 4]).as_bytes(), &mut out);
            } else {
                out.push(c);
            }
        }
        stand_ins(chunk.invalid(), &mut out);
    }
    out
}

fn to_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        if BYTES.contains(&c) {
            out.push((c as u32 & 0xff) as u8);
        } else {
            out.extend(c.encode_utf8(&mut [0; 4]).as_bytes());
        }
    }
    out
}

/// A path rule as it is printed: U+FFFD for what is not UTF-8.
pub fn shown(text: &str) -> String {
    String::from_utf8_lossy(&to_bytes(text)).into_owned()
}

/// A path as text for the rules, and back. Windows names that are not Unicode have no such text.
fn path_text(path: &Path) -> String {
    #[cfg(unix)]
    return from_bytes(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()));
    #[cfg(not(unix))]
    path.to_string_lossy().into_owned()
}

fn text_path(text: &str) -> PathBuf {
    #[cfg(unix)]
    return <OsString as std::os::unix::ffi::OsStringExt>::from_vec(to_bytes(text)).into();
    #[cfg(not(unix))]
    text.into()
}

/// A path rule from the command line, with its own bytes.
pub fn named_rule(word: &str) -> String {
    path_text(&named_file(word))
}

fn other<T>(msg: impl Into<String>) -> Result<T> {
    Err(Fault::Other(msg.into()))
}

/// The system's text for an I/O error as Go prints it: "permission denied", but on Windows as the
/// system writes it.
pub fn os_error(e: &std::io::Error) -> String {
    let text = e.to_string();
    let text = text.split(" (os error").next().unwrap_or_default();
    if cfg!(windows) {
        return text.into();
    }
    let mut chars = text.chars();
    chars.next().map_or(String::new(), |c| {
        c.to_lowercase().chain(chars).collect::<String>()
    })
}

/// A whole file, or Go's text for why it cannot be read. Go opens a directory and then fails to
/// read it.
pub fn read_file(path: &str) -> std::result::Result<Vec<u8>, String> {
    let file = named_file(path);
    std::fs::read(&file).map_err(|e| {
        if !file.is_dir() {
            return format!("open {path}: {}", os_error(&e));
        }
        let why = if cfg!(windows) {
            "Incorrect function."
        } else {
            "is a directory"
        };
        format!("read {path}: {why}")
    })
}

/// Refuses a folder of the command line whose name is not UTF-8: its text would name another one.
pub fn writable_name(dir: &str) -> Result<()> {
    if named_file(dir).to_str().is_some() {
        return Ok(());
    }
    other(format!(
        "cannot write to {dir}: the folder's name is not UTF-8; go into it and use --dir ."
    ))
}

/// Prints a "! " warning once, however many clients a command makes.
pub fn warn(msg: &str) {
    static SEEN: Mutex<Vec<String>> = Mutex::new(vec![]);
    let Ok(mut seen) = SEEN.lock() else { return };
    if !seen.iter().any(|m| m == msg) {
        eprintln!("! {msg}");
        seen.push(msg.into());
    }
}

pub fn home() -> std::result::Result<String, &'static str> {
    home_dir().map(|h| h.to_string_lossy().into_owned())
}

pub fn home_dir() -> std::result::Result<PathBuf, &'static str> {
    let (name, missing) = if cfg!(windows) {
        ("USERPROFILE", "%userprofile% is not defined")
    } else {
        ("HOME", "$HOME is not defined")
    };
    let dir = env_os(name);
    if dir.is_empty() {
        return Err(missing);
    }
    Ok(dir.into())
}

/// The first of `own`, `xdg`/ytrack and, on Windows, `windows`/ytrack whose variable is set.
fn dir_from_env(own: &str, xdg: &str, windows: &str) -> Option<PathBuf> {
    let set = |name: &str| Some(env_os(name)).filter(|v| !v.is_empty());
    if let Some(dir) = set(own) {
        return Some(dir.into());
    }
    set(xdg)
        .or_else(|| set(windows).filter(|_| cfg!(windows)))
        .map(|base| Path::new(&base).join("ytrack"))
}

pub fn config_dir() -> Result<PathBuf> {
    if let Some(dir) = dir_from_env("YTRACK_CONFIG_DIR", "XDG_CONFIG_HOME", "AppData") {
        return Ok(dir);
    }
    match home_dir() {
        Ok(home) => Ok(home.join(".config").join("ytrack")),
        Err(e) => other(format!("cannot locate the config directory: {e}")),
    }
}

/// $XDG_STATE_HOME/ytrack, %LocalAppData%\ytrack on Windows, else ~/.local/state/ytrack.
pub fn state_dir() -> Result<PathBuf> {
    let local = if cfg!(windows) { "LocalAppData" } else { "" };
    for name in ["XDG_STATE_HOME", local] {
        let base = if name.is_empty() {
            OsString::new()
        } else {
            env_os(name)
        };
        if !base.is_empty() {
            return Ok(Path::new(&base).join("ytrack"));
        }
    }
    match home_dir() {
        Ok(home) => Ok(home.join(".local").join("state").join("ytrack")),
        Err(e) => other(format!("cannot locate the state directory: {e}")),
    }
}

/// Where ytrack keeps what it can rebuild; None when no directory is known.
pub fn cache_dir() -> Option<PathBuf> {
    dir_from_env("YTRACK_CACHE_DIR", "XDG_CACHE_HOME", "LocalAppData").or_else(|| {
        let base = if cfg!(target_os = "macos") {
            "Library/Caches"
        } else {
            ".cache"
        };
        Some(home_dir().ok()?.join(base).join("ytrack"))
    })
}

/// Stands before a line break that is only there because of a separator; see `break_lines`.
const NO_BREAK: &str = "\u{fdd1}\u{fdd2}";

/// `text` with the line and paragraph separators (U+2028, U+2029) as the parser needs them. They end
/// a line for the Go build, which writes one as it is and indents what follows; for this parser
/// they are ordinary characters, and the blanks after them would be part of the string.
fn break_lines(text: &str) -> Cow<'_, str> {
    let separators = ['\u{2028}', '\u{2029}'];
    if !text.contains(separators) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    // The indentation of the block scalar (| or >) the line is in; 0 before its first line.
    let mut block = None;
    // Whether the line follows a separator that is folded, as in quotes.
    let mut folded = false;
    for line in text.split_inclusive(['\n', separators[0], separators[1]]) {
        let end = line
            .trim_end_matches(['\n', '\r', separators[0], separators[1]])
            .len();
        let (body, end) = line.split_at(end);
        let separated = end.ends_with(separators);
        let content = body.trim_start_matches(' ');
        let blanks = body.len() - content.len();
        if !content.is_empty() {
            block = match block {
                Some(0) if blanks > 0 => Some(blanks),
                Some(indent) if blanks >= indent && indent > 0 => block,
                _ => None,
            };
        }
        if let Some(indent) = block {
            if content.is_empty() && separated {
                out += &" ".repeat(indent);
            } else {
                out += body;
            }
            out += end;
            if separated {
                out += NO_BREAK;
                out.push('\n');
            }
        } else {
            // The blanks around a folded separator do not count.
            let body = if folded {
                body.trim_start_matches([' ', '\t'])
            } else {
                body
            };
            out += if separated {
                body.trim_end_matches([' ', '\t'])
            } else {
                body
            };
            out += end;
            let head = body.trim_end_matches(|c: char| c.is_ascii_digit() || "+-".contains(c));
            let head = head.strip_suffix(['|', '>']).unwrap_or_default();
            if !separated && (head.ends_with(": ") || head.trim() == "-") {
                block = Some(0);
            }
        }
        folded = separated && block.is_none();
    }
    out.into()
}

/// Reads a YAML file; a missing one is empty. `read` returns None for a document of another shape,
/// which is an error: taking it as empty would lose it on the next save.
fn read_yaml<T: Default>(path: &Path, read: impl FnOnce(&Value) -> Option<T>) -> Result<T> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return other(format!("open {}: {}", path.display(), os_error(&e))),
    };
    let text = break_lines(first_document(&text));
    // Neither message quotes the file: credentials.yml holds tokens.
    let docs = MarkedYaml::load_from_str(&text)
        .map_err(|_| Fault::Other(format!("invalid {}: not valid YAML", path.display())))?;
    match docs.first() {
        None => Ok(T::default()),
        Some(doc) => read(&Value::of(doc, &text)).ok_or_else(|| {
            Fault::Other(format!("invalid {}: unexpected contents", path.display()))
        }),
    }
}

/// The first YAML document of a file, which is all that Go reads: a later one may be broken.
fn first_document(text: &str) -> &str {
    let (mut at, mut started) = (0, false);
    for line in text.split_inclusive('\n') {
        let marks = |mark: &str| {
            let rest = line.strip_prefix(mark);
            rest.is_some_and(|r| r.is_empty() || r.starts_with([' ', '\t', '\r', '\n']))
        };
        // Nothing inside a document starts a line like this, not even a quoted text.
        if started && (marks("---") || marks("...")) {
            return &text[..at];
        }
        let content = line.trim_start_matches('\u{feff}').trim();
        started |= !content.is_empty() && !content.starts_with(['#', '%']);
        at += line.len();
    }
    text
}

/// The file a node is from.
struct Source<'a> {
    text: &'a str,
    /// Whether a `!!binary` is in it, so that only then every string is checked for it.
    binary: bool,
}

/// The text of a node in the file.
fn source_of(node: &MarkedYaml, source: &Source) -> String {
    let (from, to) = (node.span.start.index(), node.span.end.index());
    let text = source.text.chars().skip(from).take(to.saturating_sub(from));
    text.collect::<String>().trim().into()
}

/// A number or a boolean as it is written, which is what Go reads into a string: 1.50, not 1.5.
fn as_written(node: &MarkedYaml, value: &Scalar, source: &Source) -> Option<String> {
    let text = source_of(node, source);
    // An alias only has its own place, so look for its anchor before it.
    let text: String = match text.strip_prefix('*') {
        // After its tag or anchor, if it has one.
        None => text.split_whitespace().last()?.into(),
        Some(name) => {
            let before: String = source.text.chars().take(node.span.start.index()).collect();
            let (_, after) = before.rsplit_once(&format!("&{name} "))?;
            let end = |c: char| c.is_whitespace() || ",]}".contains(c);
            after.trim_start().split(end).next()?.into()
        }
    };
    // Anything else found there is not this value: better an error than a wrong one.
    (Scalar::parse_from_cow(text.as_str().into()) == *value).then_some(text)
}

/// A `!!binary` value, which is how Go writes text that is not UTF-8.
fn binary(node: &MarkedYaml, source: &Source) -> Option<String> {
    let mut text = source_of(node, source);
    let alias = text.strip_prefix('*').map(|name| format!("&{name} "));
    if let Some(anchor) = &alias {
        // An alias only has its own place, so look for its anchor before it.
        let before: String = source.text.chars().take(node.span.start.index()).collect();
        text = before.rsplit_once(anchor)?.1.into();
    }
    let mut text = text.trim_start();
    if text.starts_with('&') {
        text = text.split_once(' ')?.1.trim_start();
    }
    let text = text.strip_prefix("!!binary")?.trim_start();
    let encoded = match text.chars().next()? {
        quote @ ('"' | '\'') => text[1..].split(quote).next()?,
        '|' | '>' if alias.is_none() => text.split_once('\n')?.1,
        _ if alias.is_none() => text,
        _ => text
            .split(|c: char| c.is_whitespace() || ",]}".contains(c))
            .next()?,
    };
    let encoded: String = encoded.split_whitespace().collect();
    Some(from_bytes(&STANDARD.decode(encoded).ok()?))
}

/// A node as the Go build reads it: scalars by their text, and merge keys applied.
enum Value {
    Null,
    Text(String),
    List(Vec<Value>),
    Map(Vec<(String, Value)>),
    /// Something Go refuses. Only an error when it is read, as there.
    Bad,
}

impl Value {
    /// The document `doc` of the file `text`.
    fn of(doc: &MarkedYaml, text: &str) -> Value {
        let binary = text.contains("!!binary");
        Value::from(doc, &Source { text, binary })
    }

    fn from(node: &MarkedYaml, source: &Source) -> Value {
        match &node.data {
            YamlData::Value(Scalar::Null) => Value::Null,
            YamlData::Value(Scalar::String(s)) => {
                if source.binary
                    && let Some(text) = binary(node, source)
                {
                    return Value::Text(text);
                }
                let s = s.replace(&format!("{NO_BREAK}\n"), "");
                Value::Text(from_bytes(s.as_bytes()))
            }
            YamlData::Value(number) => {
                as_written(node, number, source).map_or(Value::Bad, Value::Text)
            }
            YamlData::Sequence(l) => {
                Value::List(l.iter().map(|n| Value::from(n, source)).collect())
            }
            YamlData::Mapping(m) => Value::map(m, source).map_or(Value::Bad, Value::Map),
            YamlData::Tagged(_, node) => Value::from(node, source),
            _ => binary(node, source).map_or(Value::Bad, Value::Text),
        }
    }

    fn map(m: &AnnotatedMapping<MarkedYaml>, source: &Source) -> Option<Vec<(String, Value)>> {
        let (mut out, mut merges): (Vec<(String, Value)>, _) = (vec![], vec![]);
        for (key, value) in m {
            // In quotes it is an ordinary key.
            if key.data.as_str() == Some("<<") && !source_of(key, source).starts_with(['"', '\'']) {
                merges = match &value.data {
                    YamlData::Sequence(l) => l.iter().collect(),
                    _ => vec![value],
                };
                continue;
            }
            match Value::from(key, source) {
                Value::Text(name) if out.iter().any(|(k, _)| *k == name) => return None,
                Value::Text(name) => out.push((name, Value::from(value, source))),
                Value::Null => {}
                _ => return None,
            }
        }
        // The mapping's own keys win, then the first of the merged ones.
        for node in merges {
            let Value::Map(merged) = Value::from(node, source) else {
                return None;
            };
            for (name, value) in merged {
                if out.iter().all(|(k, _)| *k != name) {
                    out.push((name, value));
                }
            }
        }
        Some(out)
    }

    /// A scalar's text; None for a list or a mapping. Go reads any scalar into a string.
    fn text(&self) -> Option<String> {
        match self {
            Value::Null => Some(String::new()),
            Value::Text(s) => Some(s.clone()),
            _ => None,
        }
    }

    /// The entries of a mapping, with null as an empty one.
    fn entries(&self) -> Option<&[(String, Value)]> {
        match self {
            Value::Null => Some(&[]),
            Value::Map(m) => Some(m),
            _ => None,
        }
    }
}

/// Whether yaml.v3 would read a plain `s` as something other than a string, or YAML 1.1 would.
fn needs_quotes(s: &str) -> bool {
    let words = [
        "", "~", "null", "true", "false", "y", "n", "yes", "no", "on", "off", ".nan", ".inf",
        "+.inf", "-.inf",
    ];
    if words.contains(&s.to_ascii_lowercase().as_str()) {
        return true;
    }
    if !s.starts_with(|c: char| c.is_ascii_digit() || "+-.".contains(c)) {
        return false;
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // Dates, and any other text that starts like one: quotes never change a string.
    if s.get(..4).is_some_and(digits) && s[4..].starts_with('-') {
        return true;
    }
    let plain = s.replace('_', "");
    let unsigned = plain.strip_prefix(['+', '-']).unwrap_or(&plain);
    let radix = |prefix: &str, radix| {
        unsigned
            .strip_prefix(prefix)
            .is_some_and(|d| u64::from_str_radix(d, radix).is_ok())
    };
    let number = plain
        .chars()
        .all(|c| c.is_ascii_digit() || "+-.eE".contains(c))
        && plain.parse::<f64>().is_ok_and(f64::is_finite);
    // Base 60, as in 1:30:15.5.
    let whole = s.strip_prefix(['+', '-']).unwrap_or(s);
    let sixty = whole.split_once(':').is_some_and(|(head, rest)| {
        let (rest, fraction) = rest.split_once('.').unwrap_or((rest, ""));
        let digits_ = |s: &str| s.bytes().all(|b| b.is_ascii_digit() || b == b'_');
        let minute = |p: &str| digits(p) && (p.len() == 1 || p.len() == 2 && p < "60");
        head.starts_with(|c: char| c.is_ascii_digit())
            && digits_(head)
            && digits_(fraction)
            && rest.split(':').all(minute)
    });
    number
        || sixty
        || radix("0x", 16)
        || radix("0X", 16)
        || radix("0o", 8)
        || radix("0O", 8)
        || radix("0b", 2)
        || radix("0B", 2)
}

/// `s` as yaml.v3 writes it: plain when that reads back as the same string, else quoted.
fn yaml_string(s: &str) -> String {
    let bytes = to_bytes(s);
    let Ok(s) = std::str::from_utf8(&bytes) else {
        return format!("!!binary {}", STANDARD.encode(&bytes));
    };
    // What yaml.v3 refuses unescaped, and line breaks. After a leading byte order mark it escapes
    // every character.
    let marked = s.starts_with('\u{feff}');
    let odd = |c: char| {
        marked
            || c.is_control()
            || c as u32 > 0xffff
            || matches!(
                c,
                '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
            )
    };
    if needs_quotes(s) || s.contains(odd) {
        let mut out = String::from("\"");
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\0' => out.push_str("\\0"),
                '\x07' => out.push_str("\\a"),
                '\x08' => out.push_str("\\b"),
                '\t' => out.push_str("\\t"),
                '\n' => out.push_str("\\n"),
                '\x0b' => out.push_str("\\v"),
                '\x0c' => out.push_str("\\f"),
                '\r' => out.push_str("\\r"),
                '\x1b' => out.push_str("\\e"),
                '\u{85}' => out.push_str("\\N"),
                '\u{a0}' if marked => out.push_str("\\_"),
                '\u{2028}' => out.push_str("\\L"),
                '\u{2029}' => out.push_str("\\P"),
                c if !odd(c) => out.push(c),
                c if (c as u32) < 0x100 => out.push_str(&format!("\\x{:02X}", c as u32)),
                c if (c as u32) < 0x1_0000 => out.push_str(&format!("\\u{:04X}", c as u32)),
                c => out.push_str(&format!("\\U{:08X}", c as u32)),
            }
        }
        return out + "\"";
    }
    let indicator = s.starts_with(|c: char| "#,[]{}&*!|>'\"%@`".contains(c))
        || s.starts_with("---")
        || s.starts_with("...")
        || ["-", "?", ":"].contains(&s)
        || ["- ", "? "].iter().any(|p| s.starts_with(p))
        || s.contains(": ")
        || s.ends_with(':')
        || s.contains(" #");
    if indicator || s.starts_with(' ') || s.ends_with(' ') {
        return format!("'{}'", s.replace('\'', "''"));
    }
    s.into()
}

/// Writes `data` to `path` with mode 0600, creating its directory with mode 0700, through a
/// temporary file and a rename.
pub fn write_file_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut builder = std::fs::DirBuilder::new();
    let mut options = std::fs::OpenOptions::new();
    builder.recursive(true);
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        builder.mode(0o700);
        options.mode(0o600);
    }
    builder.create(dir)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}{nanos}", std::process::id()));
    let written = options
        .open(&tmp)
        .and_then(|mut f| f.write_all(data))
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn save(path: &Path, data: &str) -> Result<()> {
    write_file_atomic(path, data.as_bytes())
        .map_err(|e| Fault::Other(format!("write {}: {}", path.display(), os_error(&e))))
}

/// What is kept of a logged-in host; never its token.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct HostEntry {
    pub key: String,
    pub url: String,
    pub user: String,
    pub auth: String,
    /// Where login put the token: "keyring" or "file".
    pub storage: String,
    pub paths: Vec<String>,
}

#[derive(Default, Debug, PartialEq)]
struct Preferences {
    browser: String,
    timezone: String,
    check_update: Option<bool>,
    auto_upgrade: Option<bool>,
}

#[derive(Default)]
pub struct Config {
    pub dir: PathBuf,
    prefs: Preferences,
    pub default_host: String,
    /// Sorted by key.
    pub hosts: Vec<HostEntry>,
}

fn read_preferences(y: &Value) -> Option<Preferences> {
    let mut prefs = Preferences::default();
    for (key, value) in y.entries()? {
        let text = value.text();
        // yaml.v3 also takes YAML 1.1's words for a bool field.
        let flag = || match text.as_deref()? {
            "" => Some(None),
            "true" | "True" | "TRUE" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" | "y" | "Y" => {
                Some(Some(true))
            }
            "false" | "False" | "FALSE" | "no" | "No" | "NO" | "off" | "Off" | "OFF" | "n"
            | "N" => Some(Some(false)),
            _ => None,
        };
        match key.as_str() {
            "browser" => prefs.browser = text?,
            "timezone" => prefs.timezone = text?,
            "check_update" => prefs.check_update = flag()?,
            "auto_upgrade" => prefs.auto_upgrade = flag()?,
            _ => {}
        }
    }
    Some(prefs)
}

fn read_host(key: &str, y: &Value) -> Option<HostEntry> {
    let mut host = HostEntry {
        key: key.into(),
        ..HostEntry::default()
    };
    for (name, value) in y.entries()? {
        match name.as_str() {
            "url" => host.url = value.text()?,
            "user" => host.user = value.text()?,
            "auth" => host.auth = value.text()?,
            "storage" => host.storage = value.text()?,
            "paths" => match value {
                Value::Null => {}
                // Go leaves out a null.
                Value::List(l) => {
                    let set = l.iter().filter(|v| !matches!(v, Value::Null));
                    host.paths = set.map(Value::text).collect::<Option<_>>()?;
                }
                _ => return None,
            },
            _ => {}
        }
    }
    Some(host)
}

fn read_hosts(y: &Value) -> Option<(String, Vec<HostEntry>)> {
    let (mut default_host, mut hosts) = (String::new(), vec![]);
    for (key, value) in y.entries()? {
        match key.as_str() {
            "default_host" => default_host = value.text()?,
            "hosts" => {
                hosts = value
                    .entries()?
                    .iter()
                    .map(|(key, v)| read_host(key, v))
                    .collect::<Option<_>>()?;
            }
            _ => {}
        }
    }
    hosts.sort_by(|a, b| a.key.cmp(&b.key));
    Some((default_host, hosts))
}

impl Config {
    pub fn load() -> Result<Config> {
        Config::load_from(config_dir()?)
    }

    fn load_from(dir: PathBuf) -> Result<Config> {
        let prefs = read_yaml(&dir.join("config.yml"), read_preferences)?;
        let (default_host, hosts) = read_yaml(&dir.join("hosts.yml"), read_hosts)?;
        Ok(Config {
            dir,
            prefs,
            default_host,
            hosts,
        })
    }

    /// The zone that decides today's date for work items; "" is the system's.
    pub fn timezone(&self) -> &str {
        &self.prefs.timezone
    }

    pub fn browser(&self) -> &str {
        &self.prefs.browser
    }

    /// Whether ytrack may ask for the latest release.
    pub fn check_update(&self) -> bool {
        self.prefs.check_update.unwrap_or(true)
    }

    /// Whether ytrack may upgrade itself. Without the release check it has nothing to upgrade to.
    pub fn auto_upgrade(&self) -> bool {
        self.check_update() && self.prefs.auto_upgrade.unwrap_or(true)
    }

    pub fn host(&self, key: &str) -> Option<&HostEntry> {
        self.hosts.iter().find(|h| h.key == key)
    }

    pub fn host_keys(&self) -> Vec<String> {
        self.hosts.iter().map(|h| h.key.clone()).collect()
    }

    fn others(&self, key: &str) -> Vec<String> {
        self.host_keys().into_iter().filter(|k| k != key).collect()
    }

    /// Adds or replaces a host, keeping the folder paths of the entry it replaces. The first host
    /// becomes the default.
    pub fn set_host(&mut self, mut entry: HostEntry) {
        if self.default_host.is_empty() {
            self.default_host.clone_from(&entry.key);
        }
        match self.hosts.binary_search_by(|h| h.key.cmp(&entry.key)) {
            Ok(at) => {
                if entry.paths.is_empty() {
                    entry.paths = std::mem::take(&mut self.hosts[at].paths);
                }
                self.hosts[at] = entry;
            }
            Err(at) => self.hosts.insert(at, entry),
        }
    }

    /// Removes a host. If it was the default, the first one left becomes the default.
    pub fn remove_host(&mut self, key: &str) {
        self.hosts.retain(|h| h.key != key);
        if self.default_host == key {
            self.default_host = self
                .hosts
                .first()
                .map(|h| h.key.clone())
                .unwrap_or_default();
        }
    }

    fn hosts_yaml(&self) -> String {
        let mut out = String::new();
        if !self.default_host.is_empty() {
            out += &format!("default_host: {}\n", yaml_string(&self.default_host));
        }
        if !self.hosts.is_empty() {
            out += "hosts:\n";
        }
        for h in &self.hosts {
            out += &format!("    {}:\n", yaml_string(&h.key));
            out += &format!("        url: {}\n", yaml_string(&h.url));
            for (name, value) in [
                ("user", &h.user),
                ("auth", &h.auth),
                ("storage", &h.storage),
            ] {
                if !value.is_empty() {
                    out += &format!("        {name}: {}\n", yaml_string(value));
                }
            }
            if !h.paths.is_empty() {
                out += "        paths:\n";
            }
            for p in &h.paths {
                out += &format!("            - {}\n", yaml_string(p));
            }
        }
        if out.is_empty() { "{}\n".into() } else { out }
    }

    /// Writes hosts.yml, and config.yml when a preference is set.
    pub fn save(&self) -> Result<()> {
        save(&self.dir.join("hosts.yml"), &self.hosts_yaml())?;
        if self.prefs == Preferences::default() {
            return Ok(());
        }
        let mut out = String::new();
        for (name, value) in [
            ("browser", &self.prefs.browser),
            ("timezone", &self.prefs.timezone),
        ] {
            if !value.is_empty() {
                out += &format!("{name}: {}\n", yaml_string(value));
            }
        }
        for (name, value) in [
            ("check_update", self.prefs.check_update),
            ("auto_upgrade", self.prefs.auto_upgrade),
        ] {
            if let Some(on) = value {
                out += &format!("{name}: {on}\n");
            }
        }
        save(&self.dir.join("config.yml"), &out)
    }

    /// The stored path of a host that names the same path as `glob`.
    pub fn find_path(&self, key: &str, glob: &str) -> Option<&str> {
        let paths = &self.host(key)?.paths;
        paths
            .iter()
            .find(|p| PathOs::HERE.same(p, glob))
            .map(String::as_str)
    }

    pub fn add_path(&mut self, key: &str, glob: &str) {
        if self.find_path(key, glob).is_none()
            && let Some(h) = self.hosts.iter_mut().find(|h| h.key == key)
        {
            h.paths.push(glob.into());
        }
    }

    /// Removes a path and says whether it was there.
    pub fn remove_path(&mut self, key: &str, glob: &str) -> bool {
        let Some(h) = self.hosts.iter_mut().find(|h| h.key == key) else {
            return false;
        };
        let before = h.paths.len();
        h.paths.retain(|p| !PathOs::HERE.same(p, glob));
        h.paths.len() < before
    }
}

/// Tokens by host key: the OS keyring, or credentials.yml when the user asked for it. Nothing
/// moves from the keyring to the file on its own.
pub struct Store {
    file: PathBuf,
}

/// Why a token was not stored.
pub enum StoreFault {
    NoKeyring(String),
    File(Fault),
}

impl Store {
    pub fn new(c: &Config) -> Store {
        Store {
            file: c.dir.join("credentials.yml"),
        }
    }

    fn read(&self) -> Result<BTreeMap<String, String>> {
        read_yaml(&self.file, |y| {
            y.entries()?
                .iter()
                .map(|(k, v)| Some((k.clone(), v.text()?)))
                .collect()
        })
    }

    fn write(&self, tokens: &BTreeMap<String, String>) -> Result<()> {
        if tokens.is_empty() {
            return match std::fs::remove_file(&self.file) {
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    other(format!("remove {}: {}", self.file.display(), os_error(&e)))
                }
                _ => Ok(()),
            };
        }
        let lines = tokens
            .iter()
            .map(|(k, v)| format!("{}: {}\n", yaml_string(k), yaml_string(v)));
        save(&self.file, &lines.collect::<String>())
    }

    /// Removes a host's token from the file and says whether there was one.
    fn delete_from_file(&self, key: &str) -> Result<bool> {
        let mut tokens = self.read()?;
        if tokens.remove(key).is_none() {
            return Ok(false);
        }
        self.write(&tokens).map(|()| true)
    }

    /// Stores a token and returns where it went: "keyring" or "file".
    pub fn set(
        &self,
        key: &str,
        token: &str,
        insecure: bool,
    ) -> std::result::Result<&'static str, StoreFault> {
        if insecure {
            let mut tokens = self.read().map_err(StoreFault::File)?;
            tokens.insert(key.into(), token.into());
            self.write(&tokens).map_err(StoreFault::File)?;
            // The keyring would win over the file; without one there is nothing to remove.
            let _ = keyring::delete(key);
            return Ok("file");
        }
        keyring::set(key, token).map_err(StoreFault::NoKeyring)?;
        // An earlier --insecure-storage login must not leave a plain-text copy behind.
        self.delete_from_file(key).map_err(StoreFault::File)?;
        Ok("keyring")
    }

    /// The stored token and its source, both empty when there is none. A keyring that fails is an
    /// error unless the file has the token, so it never reads as "not logged in".
    pub fn get(&self, key: &str) -> Result<(String, &'static str)> {
        let found = keyring::get(key);
        if let Ok(Some(token)) = &found
            && !token.is_empty()
        {
            return Ok((token.clone(), "keyring"));
        }
        if let Some(token) = self.read()?.remove(key).filter(|t| !t.is_empty()) {
            return Ok((token, "file"));
        }
        match found {
            Err(e) => other(format!(
                "could not read the token for {key} from the OS keyring: {e}"
            )),
            Ok(_) => Ok((String::new(), "")),
        }
    }

    /// Removes a token from the keyring and the file. A keyring failure counts only when the file
    /// had no copy: a host saved with --insecure-storage may have no keyring at all.
    pub fn delete(&self, key: &str) -> Result<()> {
        let removed = keyring::delete(key);
        let in_file = self.delete_from_file(key)?;
        match removed {
            Err(e) if !in_file => other(format!(
                "could not remove the token from the OS keyring: {e}"
            )),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Host {
    pub url: String,
    pub key: String,
}

impl Host {
    /// Normalizes "acme.youtrack.cloud", "https://acme.youtrack.cloud/" or a pasted REST root.
    pub fn parse(input: &str) -> Result<Host> {
        let s = input.trim();
        if s.is_empty() {
            return usage("host is empty");
        }
        let with_scheme = if s.contains("://") {
            s.to_string()
        } else {
            format!("https://{s}")
        };
        let invalid = |why: String| usage(format!("invalid host {}: {why}", quoted(input)));
        // As Go's url.Parse words its errors, in the order it finds them.
        let (address, fragment) = with_scheme.split_once('#').unwrap_or((&with_scheme, ""));
        let failed = |url: &str, why: &str| invalid(format!("parse {}: {why}", quoted(url)));
        let unparsable = |why: String| failed(address, &why);
        if address.contains(|c: char| c.is_ascii_control()) {
            return unparsable("net/url: invalid control character in URL".into());
        }
        let (scheme, rest) = address.split_once("://").unwrap_or_default();
        let scheme = scheme.to_ascii_lowercase();
        let rest = rest.split('?').next().unwrap_or_default();
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let (user, authority) = authority
            .rsplit_once('@')
            .map_or((None, authority), |(u, a)| (Some(u), a));
        // An IPv6 address has colons of its own.
        let at = match authority.rfind(']') {
            Some(end) => end + 1,
            None => authority.find(':').unwrap_or(authority.len()),
        };
        let (name, port) = authority.split_at(at);
        let number = port.strip_prefix(':').unwrap_or(port);
        if number.len() + 1 == port.len() && !number.bytes().all(|b| b.is_ascii_digit())
            || number.len() == port.len() && !port.is_empty()
        {
            return unparsable(format!("invalid port {} after host", quoted(port)));
        }
        let port = number;
        let (name, path) = match (unescape(name, true), unescape(path, false)) {
            (Ok(name), Ok(path)) => (name, path),
            (Err(why), _) | (_, Err(why)) => return unparsable(why),
        };
        if let Some(c) = name.chars().find(|c| " \\^`{|}".contains(*c)) {
            return unparsable(format!(
                "invalid character {} in host name",
                quoted(&c.to_string())
            ));
        }
        match unescape(fragment, false) {
            Err(why) if why != NOT_UTF8 => return failed(&with_scheme, &why),
            _ => {}
        }
        if scheme != "https" && scheme != "http" {
            return invalid("scheme must be http or https".into());
        }
        if authority.is_empty() {
            return invalid("missing hostname".into());
        }
        if user.is_some() {
            return invalid("credentials in the URL are not allowed".into());
        }
        let path = path.trim_end_matches('/');
        let path = path
            .strip_suffix("/api")
            .unwrap_or(path)
            .trim_end_matches('/');
        let bare = name.trim_start_matches('[').trim_end_matches(']');
        // One host has one key, so names are stored as punycode and addresses in their short form.
        let mut key = match bare.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
            Ok(IpAddr::V4(ip)) => ip.to_string(),
            Ok(IpAddr::V6(ip)) => format!("[{ip}]"),
            Err(_) => match Uts46::new().to_ascii(
                bare.as_bytes(),
                AsciiDenyList::STD3,
                Hyphens::Check,
                DnsLength::Ignore,
            ) {
                Ok(name) => name.into_owned(),
                Err(_) => return invalid(format!("idna: {}", idna_fault(bare))),
            },
        };
        if !port.is_empty() && port != if scheme == "https" { "443" } else { "80" } {
            key = format!("{key}:{port}");
        }
        key.push_str(path);
        Ok(Host {
            url: format!("{scheme}://{key}"),
            key,
        })
    }

    pub fn is_https(&self) -> bool {
        self.url.starts_with("https://")
    }

    fn is_loopback(&self) -> bool {
        let authority = self.key.split('/').next().unwrap_or_default();
        let name = authority
            .rsplit_once(':')
            .filter(|_| !authority.ends_with(']'))
            .map_or(authority, |(n, _)| n);
        name == "localhost"
            || name.ends_with(".localhost")
            || name
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }
}

/// Go keeps such bytes, but no text file can hold them as a key.
const NOT_UTF8: &str = "its escapes are not UTF-8";

/// Decodes percent escapes as Go does for a path or, with `host`, for a host name, where only a
/// percent sign and bytes above ASCII may be escaped.
fn unescape(s: &str, host: bool) -> std::result::Result<String, String> {
    let (bytes, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < bytes.len() {
        if bytes[i] != b'%' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        let digit = |at: usize| (*bytes.get(at)? as char).to_digit(16);
        match (digit(i + 1), digit(i + 2)) {
            (Some(hi), Some(lo)) if !host || hi >= 8 || (hi, lo) == (2, 5) => {
                out.push((hi * 16 + lo) as u8);
            }
            _ => {
                let bad = &bytes[i..bytes.len().min(i + 3)];
                let bad = quoted(&String::from_utf8_lossy(bad));
                return Err(format!("invalid URL escape {bad}"));
            }
        }
        i += 3;
    }
    String::from_utf8(out).map_err(|_| NOT_UTF8.into())
}

/// Why a name is not a host name, in the words of golang.org/x/net/idna.
fn idna_fault(name: &str) -> String {
    let bad = |c: &char| c.is_ascii() && !c.is_ascii_alphanumeric() && *c != '-' && *c != '.';
    if let Some(c) = name.chars().find(bad) {
        return format!("disallowed rune U+{:04X}", c as u32);
    }
    let hyphens = |l: &&str| {
        l.starts_with('-') || l.ends_with('-') || l.as_bytes().get(2..4) == Some(b"--".as_slice())
    };
    let label = name.split('.').find(hyphens).unwrap_or(name);
    format!("invalid label {}", quoted(label))
}

/// How paths compare: macOS and Windows ignore case, and Windows also takes \ as a separator and
/// a drive letter as the root. A value rather than cfg!, so tests cover every OS from one machine.
#[derive(Clone, Copy, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))] // Each build uses one; the tests use all three.
enum PathOs {
    Linux,
    Mac,
    Windows,
}

impl PathOs {
    const HERE: PathOs = if cfg!(windows) {
        PathOs::Windows
    } else if cfg!(target_os = "macos") {
        PathOs::Mac
    } else {
        PathOs::Linux
    };

    fn slashes(self, p: &str) -> String {
        if self == PathOs::Windows {
            p.replace('\\', "/")
        } else {
            p.into()
        }
    }

    /// The form two paths are compared in.
    fn fold(self, p: &str) -> String {
        let p = self.slashes(p);
        if self == PathOs::Linux {
            p
        } else {
            crate::fold::lower(&p)
        }
    }

    fn same(self, a: &str, b: &str) -> bool {
        let (a, b) = (self.slashes(a), self.slashes(b));
        a == b || self != PathOs::Linux && crate::fold::same_text(&a, &b)
    }

    fn has_drive(self, p: &str) -> bool {
        self == PathOs::Windows
            && matches!(p.as_bytes(), [d, b':', b'/', ..] if d.is_ascii_alphabetic())
    }

    /// Why `glob` cannot be a host path: it is absolute or starts with ~/, and its only wildcards
    /// are * and **.
    fn validate(self, glob: &str) -> std::result::Result<(), String> {
        if glob.is_empty() {
            return Err("empty path".into());
        }
        let bad = glob
            .chars()
            .find(|c| "?[]{}".contains(*c))
            .or_else(|| glob.starts_with('!').then_some('!'));
        if let Some(c) = bad {
            return Err(format!(
                "unsupported '{c}' in path {}: use * and ** only, e.g. /home/me/work/**",
                quoted(&shown(glob))
            ));
        }
        if is_home(glob) {
            return expand_home(glob).map(|_| ());
        }
        let g = self.slashes(glob);
        if !g.starts_with('/') && !self.has_drive(&g) {
            return Err(format!(
                "path {} is not absolute: start it with / or ~/",
                quoted(&shown(glob))
            ));
        }
        Ok(())
    }

    /// The length of the text before the first wildcard when `glob` matches one of `dirs`.
    fn matches(self, glob: &str, dirs: &[String]) -> Option<usize> {
        self.validate(glob).ok()?;
        let g = self.slashes(&expand_home(glob).ok()?);
        let g = if g.len() > 1 {
            g.trim_end_matches('/')
        } else {
            &g
        };
        let folded = self.fold(g);
        dirs.iter()
            .any(|d| glob_match(&folded, &clean(&self.fold(d))))
            .then(|| to_bytes(g.split('*').next().unwrap_or_default()).len())
    }
}

pub fn validate_path_glob(glob: &str) -> std::result::Result<(), String> {
    PathOs::HERE.validate(glob)
}

fn is_home(glob: &str) -> bool {
    glob == "~" || glob.starts_with("~/") || glob.starts_with("~\\")
}

fn expand_home(glob: &str) -> std::result::Result<String, String> {
    if !is_home(glob) {
        return Ok(glob.into());
    }
    let home = home_dir();
    let home = home.map_err(|e| format!("cannot expand ~ in {}: {e}", quoted(&shown(glob))))?;
    Ok(PathOs::HERE.slashes(&path_text(&home)) + &glob[1..])
}

/// Go's path.Clean for a slash-separated path: no empty, "." or ".." parts.
pub fn clean(p: &str) -> String {
    let rooted = p.starts_with('/');
    let mut parts: Vec<&str> = vec![];
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|l| *l != "..") => {
                parts.pop();
            }
            ".." if rooted => {}
            part => parts.push(part),
        }
    }
    let joined = parts.join("/");
    match (rooted, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".into(),
        (false, false) => joined,
    }
}

/// Matches a hosts.yml path glob: * stays within a folder, **/ is any number of folders and a
/// trailing /** also matches the folder itself.
fn glob_match(glob: &str, path: &str) -> bool {
    if glob == "/**" {
        return path.is_empty() || path.starts_with('/');
    }
    if let Some(rest) = glob.strip_prefix("**/") {
        let mut at = path;
        loop {
            if glob_match(rest, at) {
                return true;
            }
            match at.split_once('/') {
                Some((folder, next)) if !folder.is_empty() => at = next,
                _ => return false,
            }
        }
    }
    if let Some(rest) = glob.strip_prefix('*') {
        let (deep, rest) = rest.strip_prefix('*').map_or((false, rest), |r| (true, r));
        let end = if deep {
            path.len()
        } else {
            path.find('/').unwrap_or(path.len())
        };
        return (0..=end)
            .filter(|&i| path.is_char_boundary(i))
            .any(|i| glob_match(rest, &path[i..]));
    }
    match (glob.chars().next(), path.chars().next()) {
        (None, None) => true,
        (Some(a), Some(b)) if a == b => glob_match(&glob[a.len_utf8()..], &path[b.len_utf8()..]),
        _ => false,
    }
}

/// The host whose glob matches one of `dirs` with the longest text before its first wildcard, and
/// that glob. A tie goes to the first host key, except between two globs that differ only by case.
fn host_for_path(c: &Config, dirs: &[String], os: PathOs) -> Result<Option<(String, String)>> {
    let mut top: Vec<(&str, &str)> = vec![];
    let mut best = 0;
    for h in &c.hosts {
        for glob in &h.paths {
            match os.matches(glob, dirs) {
                Some(len) if top.is_empty() || len > best => {
                    top = vec![(h.key.as_str(), glob.as_str())];
                    best = len;
                }
                Some(len) if len == best => top.push((&h.key, glob)),
                _ => {}
            }
        }
    }
    for (i, a) in top.iter().enumerate() {
        if let Some(b) = top[i + 1..]
            .iter()
            .find(|b| os != PathOs::Linux && a.0 != b.0 && a.1 != b.1 && os.same(a.1, b.1))
        {
            return other(format!(
                "cannot pick a host by folder: path {} of {} and path {} of {} differ only by \
                 case, and case does not matter on this OS; remove one with `ytrack auth paths --remove`",
                quoted(&shown(a.1)),
                a.0,
                quoted(&shown(b.1)),
                b.0
            ));
        }
    }
    Ok(top
        .first()
        .map(|(key, glob)| (key.to_string(), glob.to_string())))
}

fn display(p: &Path) -> String {
    let text = path_text(p);
    // Windows resolves links to a path with this prefix, which no glob has.
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

/// The working directory as the shell names it and, when it differs, with its links resolved.
pub fn work_dirs() -> Vec<String> {
    rule_dirs().iter().map(|d| shown(d)).collect()
}

/// `work_dirs` as the path rules compare them.
fn rule_dirs() -> Vec<String> {
    let Ok(real) = std::env::current_dir().and_then(std::fs::canonicalize) else {
        return vec![];
    };
    let named = PathBuf::from(env_os("PWD"));
    let mut dirs = vec![];
    if named.is_absolute() && std::fs::canonicalize(&named).is_ok_and(|p| p == real) {
        dirs.push(display(&named));
    }
    let real = display(&real);
    if !dirs.contains(&real) {
        dirs.push(real);
    }
    dirs
}

/// The folder in the main checkout that stands for `dir` in a linked git worktree, read from the
/// worktree's .git file and its commondir file, so no git binary is needed. None in a main
/// checkout, a submodule and outside a repository.
fn main_checkout(dir: &str) -> Option<String> {
    let dir = text_path(dir);
    let root = dir.ancestors().find(|d| d.join(".git").exists())?;
    if root.join(".git").is_dir() {
        return None;
    }
    let gitdir = path_in_file(&root.join(".git"), "gitdir: ", root)?;
    let common = path_in_file(&gitdir.join("commondir"), "", &gitdir)?;
    let main = common.parent()?;
    // A bare repository has no checkout: the folder that holds it stands for one.
    if common.file_name().is_none_or(|n| n != ".git") {
        return Some(display(main));
    }
    Some(display(&main.join(dir.strip_prefix(root).ok()?)))
}

/// The path after `prefix` in a one-line file; a relative one is taken against `base`.
fn path_in_file(file: &Path, prefix: &str, base: &Path) -> Option<PathBuf> {
    let text = from_bytes(&std::fs::read(file).ok()?);
    let path = text.lines().next()?.trim().strip_prefix(prefix)?;
    if path.is_empty() {
        return None;
    }
    let joined = PathOs::HERE.slashes(&path_text(&base.join(text_path(path))));
    Some(text_path(&clean(&joined)))
}

/// Why a host was picked.
#[derive(Clone, Default, Debug)]
pub struct Resolution {
    /// "flag", "url", "env", "key", "path", "path (main checkout)" or "default".
    pub source: &'static str,
    /// The path that matched, when a folder rule picked the host.
    pub glob: String,
    /// The project of the issue key, when that picked the host.
    project: String,
    /// The key the user named with --host or $YTRACK_HOST.
    named: String,
}

pub const MAIN_CHECKOUT: &str = "path (main checkout)";

impl Resolution {
    fn from(source: &'static str) -> Resolution {
        Resolution {
            source,
            ..Resolution::default()
        }
    }

    /// Completes "<host> chosen ...".
    pub fn why(&self) -> String {
        match self.source {
            "flag" => "by --host".into(),
            "url" => "by the issue URL".into(),
            "env" => "by YTRACK_HOST".into(),
            "key" => format!("because it has project {}", self.project),
            "path" => format!("by the folder rule {}", self.glob),
            MAIN_CHECKOUT => format!(
                "by the folder rule {} (this worktree's main checkout)",
                self.glob
            ),
            _ => "as the default host".into(),
        }
    }
}

/// The host a folder rule picks here. When none matches and this is a linked git worktree, the
/// rules are matched against its main checkout, so a worktree kept elsewhere gets the same host.
fn folder_rule(c: &Config) -> Result<Option<(String, Resolution)>> {
    if c.hosts.iter().all(|h| h.paths.is_empty()) {
        return Ok(None);
    }
    let dirs = rule_dirs();
    let mut source = "path";
    let mut found = host_for_path(c, &dirs, PathOs::HERE)?;
    if found.is_none() {
        let main: Vec<String> = dirs.iter().filter_map(|d| main_checkout(d)).collect();
        source = MAIN_CHECKOUT;
        found = host_for_path(c, &main, PathOs::HERE)?;
    }
    Ok(found.map(|(key, glob)| {
        let mut why = Resolution::from(source);
        why.glob = shown(&glob);
        (key, why)
    }))
}

/// The logged-in hosts among `keys` that a command run here may ask or name: a host tied to
/// folders by `auth paths` is left out unless a folder rule picks it here.
pub fn suggestable(c: &Config, keys: &[String]) -> Vec<String> {
    let here = folder_rule(c).ok().flatten().map(|(key, _)| key);
    keys.iter()
        .filter(|k| c.host(k).is_none_or(|h| h.paths.is_empty()) || here.as_ref() == Some(k))
        .cloned()
        .collect()
}

/// Whether `auth paths` ties a host to other folders than this one.
pub fn is_fenced(c: &Config, key: &str) -> bool {
    suggestable(c, &[key.into()]).is_empty()
}

/// A Go duration such as 30s, 1m30s or 1.5h.
fn parse_go_duration(s: &str) -> Option<Duration> {
    let number = |c: char| c.is_ascii_digit() || c == '.';
    let mut rest = s;
    let mut ms = 0.0;
    while !rest.is_empty() {
        let (n, tail) = rest.split_at(rest.find(|c| !number(c))?);
        let (unit, tail) = tail.split_at(tail.find(number).unwrap_or(tail.len()));
        ms += n.parse::<f64>().ok()?
            * match unit {
                "h" => 3_600_000.0,
                "m" => 60_000.0,
                "s" => 1000.0,
                "ms" => 1.0,
                "us" => 1e-3,
                "ns" => 1e-6,
                _ => return None,
            };
        rest = tail;
    }
    (ms > 0.0).then(|| Duration::from_millis((ms as u64).max(1)))
}

/// $YTRACK_TIMEOUT; None when it is unset or, with a warning, invalid.
pub fn request_timeout() -> Option<Duration> {
    let asked = env("YTRACK_TIMEOUT");
    if asked.is_empty() {
        return None;
    }
    let timeout = parse_go_duration(&asked);
    if timeout.is_none() {
        warn(&format!(
            "ignoring YTRACK_TIMEOUT={}: want a positive duration such as 30s or 2m; using 1m0s",
            quoted(&asked)
        ));
    }
    timeout
}

/// How long an answer to "does this host have project P" is trusted.
const PROJECT_TTL_MS: i64 = 7 * 24 * 3_600_000;

#[derive(Serialize, Deserialize)]
struct ProjectEntry {
    has: bool,
    checked: String,
}

/// Which hosts have which projects, by "<service URL> <PROJECT>". Only a hint: a missing, old or
/// unreadable file means "unknown", and a failed write is ignored.
struct ProjectCache {
    file: PathBuf,
}

impl ProjectCache {
    /// The entries with their times; one bad time spoils the file, as it does for Go.
    fn read(&self) -> BTreeMap<String, (ProjectEntry, i64)> {
        let read = || {
            let text = std::fs::read(&self.file).ok()?;
            serde_json::from_slice::<BTreeMap<String, ProjectEntry>>(&text)
                .ok()?
                .into_iter()
                .map(|(k, e)| {
                    let at = parse_rfc3339(&e.checked)?;
                    Some((k, (e, at)))
                })
                .collect::<Option<_>>()
        };
        read().unwrap_or_default()
    }

    fn lookup(&self, url: &str, project: &str, now: i64) -> Option<bool> {
        let (e, at) = self.read().remove(&format!("{url} {project}"))?;
        (0..=PROJECT_TTL_MS).contains(&(now - at)).then_some(e.has)
    }

    fn store(&self, url: &str, project: &str, has: bool, now: i64) {
        let mut all: BTreeMap<String, ProjectEntry> = self
            .read()
            .into_iter()
            .filter(|(_, (_, at))| now - at <= PROJECT_TTL_MS)
            .map(|(k, (e, _))| (k, e))
            .collect();
        let checked = rfc3339(now);
        all.insert(format!("{url} {project}"), ProjectEntry { has, checked });
        if let Ok(text) = serde_json::to_vec(&all) {
            let _ = write_file_atomic(&self.file, &text);
        }
    }
}

/// The project short names the cache knows.
pub fn cached_projects() -> Vec<String> {
    let cache = cache_dir().map(|d| ProjectCache {
        file: d.join("projects.json"),
    });
    let known = cache.map(|c| c.read()).unwrap_or_default();
    let names = known.keys().filter_map(|k| k.rsplit(' ').next());
    let names: std::collections::BTreeSet<&str> = names.filter(|n| !n.is_empty()).collect();
    names.into_iter().map(String::from).collect()
}

/// Epoch milliseconds of an RFC 3339 time, with any fraction and offset.
fn parse_rfc3339(s: &str) -> Option<i64> {
    s.parse::<jiff::Timestamp>()
        .ok()
        .map(|t| t.as_millisecond())
}

/// The project of a readable issue ID, in capitals: APP for app-123. None for a database ID.
fn issue_project(id: &str) -> Option<String> {
    let (project, number) = id.rsplit_once('-')?;
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    (project.starts_with(|c: char| c.is_ascii_alphabetic())
        && project.chars().all(word)
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit()))
    .then(|| project.to_ascii_uppercase())
}

fn is_not_found(f: &Fault) -> bool {
    matches!(f, Fault::Api { status: 404, .. })
}

fn with_suffix(f: Fault, suffix: &str) -> Fault {
    match f {
        Fault::Api { status, code, msg } => Fault::Api {
            status,
            code,
            msg: msg + suffix,
        },
        f => f,
    }
}

/// Ends a not-found when a host tied to other folders might own the key: how to pick another host,
/// without naming that one.
const PICK_HINT: &str = "; to use another logged-in host, pass --host <host>, or tie this folder \
    to it with `ytrack auth paths add '<dir>/**' --host <host>`";

/// Asks which logged-in hosts have a project.
struct Probe<'a> {
    app: &'a App,
    c: &'a Config,
    project: &'a str,
    cache: Option<ProjectCache>,
}

impl Probe<'_> {
    /// Whether the host has the project and whether the cache said so; None when unknown. Without
    /// `lookup` only the cache is asked, and with `refresh` only the host.
    fn has(&self, key: &str, lookup: bool, refresh: bool) -> Option<(bool, bool)> {
        // By URL, so a key logged in again at another URL does not reuse old answers.
        let host = Host::parse(&self.c.host(key)?.url).ok()?;
        let cache = self.cache.as_ref();
        if !refresh
            && let Some(has) = cache.and_then(|c| c.lookup(&host.url, self.project, now_ms()))
        {
            return Some((has, true));
        }
        if !lookup {
            return None;
        }
        let (token, _) = Store::new(self.c).get(key).ok()?;
        if token.is_empty() {
            return None;
        }
        let has = has_project(&self.app.client_for(&host, token), self.project).ok()?;
        if let Some(cache) = cache {
            cache.store(&host.url, self.project, has, now_ms());
        }
        Some((has, false))
    }

    /// The hosts in `others` that have the project, and whether the answer for `picked` was
    /// cached. None when `picked` has it or an answer is unknown.
    fn owners(&self, picked: &str, others: &[String], lookup: bool) -> Option<(Vec<String>, bool)> {
        let (has, cached) = self.has(picked, lookup, false)?;
        if has {
            return None;
        }
        let mut owners = vec![];
        for key in others {
            if self.has(key, lookup, false)?.0 {
                owners.push(key.clone());
            }
        }
        Some((owners, cached))
    }

    /// The only other host with the project. Before a write, a cached "`picked` lacks it" is asked
    /// again: the project may be new.
    fn owner(&self, picked: &str, others: &[String], write: bool) -> Option<String> {
        let (mut owners, cached) = self.owners(picked, others, write)?;
        if owners.len() != 1 || (write && cached && self.has(picked, true, true)?.0) {
            return None;
        }
        owners.pop()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShortName {
    short_name: Option<String>,
}

/// Whether the account can see the project: pages through the projects up to the first match. A
/// server may cap $top, so only a page shorter than the first one, or an empty one, is the last.
fn has_project(client: &Client, project: &str) -> Result<bool> {
    let started = Instant::now();
    let (mut skip, mut full) = (0, 0);
    loop {
        let path = format!("/api/admin/projects?fields=shortName&$skip={skip}&$top=100");
        let page: Vec<ShortName> = client.json("GET", &path, None)?;
        let named = |p: &ShortName| {
            let name = p.short_name.as_deref().unwrap_or_default();
            crate::fold::same_text(name, project)
        };
        if page.iter().any(named) {
            return Ok(true);
        }
        if page.is_empty() || page.len() < full {
            return Ok(false);
        }
        if started.elapsed() > client.timeout * 10 {
            return other("paginated request stopped");
        }
        if full == 0 {
            full = page.len();
        }
        skip += page.len();
    }
}

/// What a run knows before its command starts.
pub struct App {
    pub io: Io,
    pub version: &'static str,
    pub host_flag: String,
    pub debug: bool,
}

impl App {
    /// Picks the host and says why: --host, the service URL of an issue URL argument ("" without
    /// one), $YTRACK_HOST, a folder rule, then the default host. A known host keeps its stored URL.
    pub fn resolve_host(&self, c: &Config, service_url: &str) -> Result<(Host, Resolution)> {
        let named = [
            ("flag", self.host_flag.clone()),
            ("url", service_url.to_string()),
            ("env", env("YTRACK_HOST")),
        ];
        let (input, mut why) = match named.into_iter().find(|(_, v)| !v.is_empty()) {
            Some((source, input)) => (input, Resolution::from(source)),
            None => folder_rule(c)?
                .unwrap_or_else(|| (c.default_host.clone(), Resolution::from("default"))),
        };
        if input.is_empty() {
            return Err(Fault::Auth(
                "no YouTrack host configured; run `ytrack auth login` or set YTRACK_HOST".into(),
            ));
        }
        let host = Host::parse(&input)?;
        if matches!(why.source, "flag" | "env") {
            why.named.clone_from(&host.key);
        }
        let stored = c.host(&host.key).filter(|e| !e.url.is_empty());
        let stored = stored.and_then(|e| Host::parse(&e.url).ok());
        Ok((stored.unwrap_or(host), why))
    }

    /// The token for a host and where it came from, both empty when there is none. $YTRACK_TOKEN
    /// wins; sending it to a host that is neither logged in nor named by the user is worth a
    /// warning.
    pub fn resolve_token(
        &self,
        c: &Config,
        host: &Host,
        why: &Resolution,
    ) -> Result<(String, &'static str)> {
        let given = env("YTRACK_TOKEN");
        if given.is_empty() {
            return Store::new(c).get(&host.key);
        }
        if c.host(&host.key).is_none() && why.named != host.key {
            warn(&format!(
                "sending YTRACK_TOKEN to {}, which is not a logged-in host in hosts.yml",
                host.key
            ));
        }
        Ok((given, "YTRACK_TOKEN"))
    }

    /// A client for a host and token that are already known.
    pub fn client_for(&self, host: &Host, token: String) -> Client {
        self.client_from(host, token, String::new())
    }

    fn client_from(&self, host: &Host, token: String, from: String) -> Client {
        let timeout = request_timeout().unwrap_or(Duration::from_secs(60));
        self.client_within(host, token, from, timeout)
    }

    /// A client with `timeout`, not $YTRACK_TIMEOUT, as the limit of each request.
    pub fn client_within(
        &self,
        host: &Host,
        token: String,
        from: String,
        timeout: Duration,
    ) -> Client {
        if !host.is_https() && !host.is_loopback() {
            warn(&format!(
                "{} uses plain http; requests and tokens are sent unencrypted",
                host.url
            ));
        }
        let debug = self.debug
            || !matches!(
                env("YTRACK_DEBUG").to_ascii_lowercase().as_str(),
                "" | "0" | "f" | "false"
            );
        Client::new(
            &host.url,
            token,
            &format!("ytrack/{}", self.version),
            timeout,
            debug,
            from,
        )
    }

    fn connect(&self, c: &Config, host: Host, why: &Resolution) -> Result<(Client, Host)> {
        let key = &host.key;
        let (token, _) = self.resolve_token(c, &host, why)?;
        if token.is_empty() {
            return Err(Fault::Auth(format!(
                "not logged in to {key}; run `ytrack auth login --host {key}` or set YTRACK_TOKEN"
            )));
        }
        // Errors name the host only when another one could have been meant.
        let from = if c.others(key).is_empty() {
            String::new()
        } else {
            format!(" from {key} (chosen {})", why.why())
        };
        Ok((self.client_from(&host, token, from), host))
    }

    /// A client for the host and token this run resolves to; exit 4 when either is missing.
    pub fn client(&self) -> Result<(Client, Host)> {
        let c = Config::load()?;
        let (host, why) = self.resolve_host(&c, "")?;
        self.connect(&c, host, &why)
    }

    /// Runs `run` for a command about issue `id`, with a client for the host that owns it.
    ///
    /// `service_url` is the one of an issue URL argument, else "". When only a folder rule or the
    /// default host picked the host, that host does not have the issue's project and exactly one
    /// other logged-in host does, `run` gets that host and a line on stderr says so. The project
    /// cache answers first. Without an answer there, a read goes to the picked host and only its
    /// 404 starts the lookup and one more `run`; with `write` the lookup comes first, so a write
    /// never reaches a host that does not own the key. Several owners are named after the 404.
    /// Hosts that `auth paths` ties to other folders are never asked, used or named.
    pub fn with_issue_host_in<T>(
        &self,
        c: &Config,
        id: &str,
        service_url: &str,
        write: bool,
        mut run: impl FnMut(&Client, &Host) -> Result<T>,
    ) -> Result<T> {
        let (host, why) = self.resolve_host(c, service_url)?;
        let picked = host.key.clone();
        let mut run_at = |host: Host, why: &Resolution| {
            let (client, host) = self.connect(c, host, why)?;
            run(&client, &host)
        };
        let guessed = matches!(why.source, "path" | MAIN_CHECKOUT | "default");
        let project = match issue_project(id) {
            Some(p) if guessed && env("YTRACK_TOKEN").is_empty() => p,
            _ => return run_at(host, &why),
        };
        let all = c.others(&picked);
        let others = suggestable(c, &all);
        let fenced = others.len() < all.len();
        let probe = Probe {
            app: self,
            c,
            project: &project,
            cache: cache_dir().map(|d| ProjectCache {
                file: d.join("projects.json"),
            }),
        };
        if others.is_empty() {
            return run_at(host, &why).map_err(|f| {
                let lacks = || matches!(probe.has(&picked, true, false), Some((false, _)));
                if fenced && is_not_found(&f) && lacks() {
                    return with_suffix(f, PICK_HINT);
                }
                f
            });
        }
        // Says so, then gives the owner's address and the reason for it.
        let switch_to = |owner: &str| -> Result<(Host, Resolution)> {
            let picker = if why.source == "default" {
                "the default host is"
            } else {
                "the folder rule picked"
            };
            eprintln!("using {owner} for {project}-* ({picker} {picked})");
            let mut why = Resolution::from("key");
            why.project.clone_from(&project);
            let url = c.host(owner).map_or("", |h| &h.url);
            Ok((Host::parse(url)?, why))
        };
        if let Some(owner) = probe.owner(&picked, &others, write) {
            let (host, why) = switch_to(&owner)?;
            return run_at(host, &why);
        }
        let fault = match run_at(host, &why) {
            Err(f) if is_not_found(&f) => f,
            done => return done,
        };
        match probe.owners(&picked, &others, true) {
            Some((owners, _)) if owners.is_empty() && fenced => Err(with_suffix(fault, PICK_HINT)),
            Some((owners, _)) if owners.len() == 1 && !write => {
                let (host, why) = switch_to(&owners[0])?;
                run_at(host, &why)
            }
            Some((owners, _)) if !owners.is_empty() => {
                let tries: Vec<String> = owners.iter().map(|o| format!("--host {o}")).collect();
                Err(with_suffix(fault, &format!("; try {}", tries.join(" or "))))
            }
            _ => Err(fault),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::Arc;

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ytrack-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        // Windows adds a prefix that git never writes and after which ".." means nothing.
        let plain = dir.to_str().unwrap().trim_start_matches(r"\\?\");
        plain.into()
    }

    fn entry(key: &str, url: &str, paths: &[&str]) -> HostEntry {
        HostEntry {
            key: key.into(),
            url: url.into(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
            ..HostEntry::default()
        }
    }

    fn with_hosts(hosts: Vec<HostEntry>) -> Config {
        let mut c = Config::default();
        for h in hosts {
            c.set_host(h);
        }
        c
    }

    #[test]
    fn given_a_path_glob_it_follows_the_folder_rules() {
        assert!(
            glob_match("/w/**", "/w")
                && glob_match("/w/**", "/w/a/b")
                && !glob_match("/w/**", "/work")
        );
        assert!(glob_match("/w/*/src", "/w/app/src") && !glob_match("/w/*/src", "/w/a/b/src"));
        assert!(glob_match("/w/**/src", "/w/a/b/src") && glob_match("/w/**/src", "/w/src"));
    }

    #[test]
    fn given_another_os_paths_compare_as_there() {
        let at = |os: PathOs, glob: &str, dir: &str| os.matches(glob, &[dir.into()]).is_some();
        assert!(at(PathOs::Mac, "/Code/**", "/code/app"));
        assert!(!at(PathOs::Linux, "/Code/**", "/code/app"));
        assert!(at(PathOs::Windows, r"c:\Code\**", r"C:\code\app"));
        assert!(at(PathOs::Windows, "C:/Code/", r"C:\Code"));
        assert!(!at(PathOs::Linux, "C:/Code/**", "C:/Code/app"));
        assert!(at(PathOs::Linux, "/a/b/", "/a/./x/../b"));
    }

    #[test]
    fn given_several_matching_paths_the_most_specific_wins() {
        let c = with_hosts(vec![
            entry("a.example", "", &["/w/**", "/w/deep/x/**"]),
            entry("b.example", "", &["/w/**", "/w/deep/**"]),
        ]);
        let pick = |dir: &str| {
            host_for_path(&c, &[dir.into()], PathOs::Linux)
                .unwrap()
                .map(|(k, _)| k)
        };
        assert_eq!(pick("/w/deep/y").as_deref(), Some("b.example"));
        assert_eq!(pick("/w/deep/x/y").as_deref(), Some("a.example"));
        assert_eq!(pick("/w/other").as_deref(), Some("a.example"));
        assert_eq!(pick("/elsewhere"), None);
    }

    #[test]
    fn given_two_hosts_whose_paths_differ_only_by_case_it_picks_neither_where_case_is_ignored() {
        let c = with_hosts(vec![
            entry("a.example", "", &["/Work/**"]),
            entry("b.example", "", &["/work/**"]),
        ]);
        let dirs = ["/work/x".to_string()];
        let e = host_for_path(&c, &dirs, PathOs::Mac).unwrap_err();
        assert!(e.message().contains("differ only by case"));
        let found = host_for_path(&c, &dirs, PathOs::Linux).unwrap().unwrap();
        assert_eq!(found.0, "b.example");
    }

    #[test]
    fn given_a_linked_worktree_it_maps_the_folder_into_the_main_checkout() {
        let base = temp_dir("worktree");
        let (git, tree) = (base.join("repo/.git/worktrees/wt"), base.join("else/wt"));
        std::fs::create_dir_all(&git).unwrap();
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", git.display())).unwrap();
        let at = |d: &Path| main_checkout(d.to_str().unwrap()).map(PathBuf::from);
        // Without a commondir file it is a submodule.
        assert_eq!(at(&tree), None);
        std::fs::write(git.join("commondir"), "../..\n").unwrap();
        assert_eq!(at(&tree.join("sub")), Some(base.join("repo/sub")));
        assert_eq!(at(&base.join("repo")), None);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn given_go_durations_it_reads_them_and_refuses_the_rest() {
        assert_eq!(parse_go_duration("1m30s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_go_duration("1.5s"), Some(Duration::from_millis(1500)));
        assert_eq!(
            [
                parse_go_duration("30"),
                parse_go_duration(""),
                parse_go_duration("-5s")
            ],
            [None; 3]
        );
    }

    #[test]
    fn given_a_string_it_writes_the_yaml_go_writes() {
        // The right side is yaml.v3's output for each string.
        for (s, want) in [
            ("acme.youtrack.cloud", "acme.youtrack.cloud"),
            ("127.0.0.1:8080", "127.0.0.1:8080"),
            ("[::1]:8080", "'[::1]:8080'"),
            ("perm-am9obg==.x", "perm-am9obg==.x"),
            ("~/work/**", "~/work/**"),
            ("/x: y", "'/x: y'"),
            ("/a #b", "'/a #b'"),
            ("/q'\"\\", "/q'\"\\"),
            (" /lead", "' /lead'"),
            ("/ñ", "/ñ"),
            ("/a\tb", r#""/a\tb""#),
            ("/😀", r#""/\U0001F600""#),
            ("", r#""""#),
            ("123", r#""123""#),
            ("1e3", r#""1e3""#),
            ("0x1f", r#""0x1f""#),
            ("1:30", r#""1:30""#),
            ("2001-01-02", r#""2001-01-02""#),
            ("yes", r#""yes""#),
            ("null", r#""null""#),
        ] {
            assert_eq!(yaml_string(s), want);
            let text = format!("k: {want}\n");
            let docs = MarkedYaml::load_from_str(&text).unwrap();
            let value = Value::of(&docs[0], &text);
            assert_eq!(value.entries().unwrap()[0].1.text().as_deref(), Some(s));
        }
    }

    #[test]
    fn given_line_separators_as_go_writes_them_it_reads_the_same_string() {
        // The right side is yaml.v3's output for each string, in a mapping in a mapping.
        for (s, want) in [
            ("a\u{2028}b", "'a\u{2028}        b'"),
            ("a\u{2028}\u{2029}b", "'a\u{2028}\u{2029}        b'"),
            ("\u{2028}it's", "'\u{2028}        it''s'"),
            ("a\u{2029}", "'a\u{2029}'"),
            ("a\u{2028} b", r#""a\L b""#),
            ("a\u{85}b", r#""a\Nb""#),
            ("a\u{2028}\nb", "|-\n        a\u{2028}\n        b"),
            ("a\n\u{2028}b", "|-\n        a\n\u{2028}        b"),
            (
                "a\n  b\u{2028}  c",
                "|-\n        a\n          b\u{2028}          c",
            ),
            ("a\u{2028}b\n", "|\n        a\u{2028}        b"),
        ] {
            let text = format!("k:\n    j: {want}\n    l: x\n");
            let text = break_lines(&text);
            let docs = MarkedYaml::load_from_str(&text).unwrap();
            let value = Value::of(&docs[0], &text);
            let inner = value.entries().unwrap()[0].1.entries().unwrap();
            assert_eq!(inner[0].1.text().as_deref(), Some(s), "{want:?}");
            assert_eq!(inner[1].1.text().as_deref(), Some("x"), "{want:?}");
        }
        // Ends in a separator, so the next key follows on the same line.
        let text = break_lines("z:\n  k: |+\n    a\n\u{2028}  l: x\n");
        let docs = MarkedYaml::load_from_str(&text).unwrap();
        let value = Value::of(&docs[0], &text);
        let entries = value.entries().unwrap()[0].1.entries().unwrap();
        assert_eq!(entries[0].1.text().as_deref(), Some("a\n\u{2028}"));
        assert_eq!(entries[1].1.text().as_deref(), Some("x"));
    }

    #[test]
    fn given_bytes_that_are_not_utf8_the_text_for_them_leads_back() {
        for bytes in [
            &b"/w/caf\xe9/**"[..],
            b"\xff\xfe\x80",
            b"plain",
            "é😀\u{10f7e9}\u{10ffff}".as_bytes(),
            b"\xf4\x8f\x9f",
        ] {
            assert_eq!(to_bytes(&from_bytes(bytes)), bytes);
        }
        assert_eq!(from_bytes("é😀".as_bytes()), "é😀");
        assert_eq!(shown(&from_bytes(b"/caf\xe9/x")), "/caf\u{fffd}/x");
    }

    #[test]
    fn given_binary_values_from_go_it_keeps_their_bytes_through_a_save() {
        let dir = temp_dir("binary");
        // The long one is broken into lines as Go does it.
        let long = [b'\xe9'; 60];
        let lines = STANDARD.encode(long);
        let text = format!(
            "x: &x !!binary L3gv6S8qKg==\nhosts:\n    a.example:\n        url: https://a.example\n        \
             user: !!binary 6Q==\n        paths:\n            - !!binary L3cvY2Fm6S8qKg==\n            \
             - /plain/**\n            - !!binary |\n              {}\n              {}\n            \
             - *x\n            - !!binary \"/w==\"\n",
            &lines[..70],
            &lines[70..]
        );
        std::fs::write(dir.join("hosts.yml"), text).unwrap();
        let mut c = Config::load_from(dir.clone()).unwrap();
        c.set_host(entry("b.example", "https://b.example", &[]));
        c.save().unwrap();
        let back = Config::load_from(dir.clone()).unwrap();
        assert_eq!(back.hosts, c.hosts);
        let host = back.host("a.example").unwrap();
        assert_eq!(to_bytes(&host.user), b"\xe9");
        let paths: Vec<Vec<u8>> = host.paths.iter().map(|p| to_bytes(p)).collect();
        let want: [&[u8]; 5] = [
            b"/w/caf\xe9/**",
            b"/plain/**",
            &long,
            b"/x/\xe9/**",
            b"\xff",
        ];
        assert_eq!(paths, want);
        let saved = std::fs::read_to_string(dir.join("hosts.yml")).unwrap();
        assert!(
            saved.contains("            - !!binary L3cvY2Fm6S8qKg==\n"),
            "{saved}"
        );

        let at = |name: &[u8]| host_for_path(&back, &[from_bytes(name)], PathOs::Linux);
        let found = at(b"/w/caf\xe9/deep").unwrap().unwrap();
        assert_eq!(found.0, "a.example");
        assert_eq!(at(b"/w/caf\xe8/deep").unwrap(), None);

        let store = Store {
            file: dir.join("credentials.yml"),
        };
        std::fs::write(&store.file, "a: !!binary /w==\nb: perm-b\n").unwrap();
        let mut tokens = store.read().unwrap();
        tokens.insert("c".into(), "perm-c".into());
        store.write(&tokens).unwrap();
        let saved = std::fs::read_to_string(&store.file).unwrap();
        assert_eq!(saved, "a: !!binary /w==\nb: perm-b\nc: perm-c\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn given_a_broken_second_document_it_reads_the_first() {
        let dir = temp_dir("documents");
        let file = dir.join("config.yml");
        for (text, want) in [
            ("browser: a\n---\n: : :\n[\n", Some("a")),
            ("# c\n%YAML 1.1\n---\nbrowser: a\n...\n[\n", Some("a")),
            ("--- # c\nbrowser: '---x'\n--- [\n", Some("---x")),
            ("---\n---\nbrowser: a\n", Some("")),
            ("browser: [\n---\nbrowser: a\n", None),
        ] {
            std::fs::write(&file, text).unwrap();
            let read = read_yaml(&file, read_preferences).ok();
            assert_eq!(read.map(|p| p.browser).as_deref(), want, "{text}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn given_a_failed_save_no_temporary_file_is_left() {
        let dir = temp_dir("failed-save");
        // A folder with something in it cannot be replaced by a file.
        std::fs::create_dir_all(dir.join("hosts.yml/x")).unwrap();
        assert!(write_file_atomic(&dir.join("hosts.yml"), b"new").is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn given_merge_keys_aliases_and_numbers_it_reads_what_go_reads() {
        let text = r#"
a: &a {url: https://a, user: anna, storage: file}
b: &b
  url: https://b
  auth: &n 1.50
  user: ~
h: &h https://h
default_host: *h
hosts:
  one: {<<: *a, user: own}
  two:
    user: ~
    <<: [*b, *a]
  three: {url: *h, user: 007, auth: *n, storage: 0x1F, paths: [~, /x, *h]}
  five:
    url: |-
      a
      b
    user: >
      c
      d
  four: {"<<": {url: no}, url: +12, user: !!float 2.50, auth: TRUE}
"#;
        let docs = MarkedYaml::load_from_str(text).unwrap();
        let (default_host, hosts) = read_hosts(&Value::of(&docs[0], text)).unwrap();
        assert_eq!(default_host, "https://h");
        let got = |key: &str| {
            let h = hosts.iter().find(|h| h.key == key).unwrap();
            [&h.url, &h.user, &h.auth, &h.storage].map(String::as_str)
        };
        assert_eq!(got("one"), ["https://a", "own", "", "file"]);
        assert_eq!(got("two"), ["https://b", "", "1.50", "file"]);
        assert_eq!(got("three"), ["https://h", "007", "1.50", "0x1F"]);
        assert_eq!(got("four"), ["+12", "2.50", "TRUE", ""]);
        assert_eq!(got("five"), ["a\nb", "c d\n", "", ""]);
        let three = hosts.iter().find(|h| h.key == "three").unwrap();
        assert_eq!(three.paths, ["/x", "https://h"]);
    }

    #[test]
    fn given_a_value_it_cannot_read_it_fails_instead_of_leaving_it_out() {
        for text in [
            "hosts: {a: {<<: 1}}",
            "hosts: {a: {<<: [1]}}",
            "hosts: {a: {url: [x]}}",
            "hosts: {a: {user: !!binary am*vZQ==}}",
            "hosts: {a: &a {url: x, <<: *a}}",
            // The anchor is not where a search of the text finds it.
            "x: &n 1.50 # &n 9\nhosts: {a: {user: *n}}",
        ] {
            let docs = MarkedYaml::load_from_str(text).unwrap();
            assert!(read_hosts(&Value::of(&docs[0], text)).is_none(), "{text}");
        }
    }

    #[test]
    fn given_escapes_in_a_host_path_the_key_has_the_characters() {
        let key = |s: &str| Host::parse(s).map(|h| h.key);
        assert_eq!(
            key("https://a.example/%41%20b/api").unwrap(),
            "a.example/A b"
        );
        assert_eq!(key("https://a.example/%C3%A9%2F").unwrap(), "a.example/é");
        assert_eq!(key("https://a%C3%A9.example").unwrap(), "xn--a-bga.example");
        for (bad, why) in [
            ("a.example/%zz", "invalid URL escape \"%zz\""),
            ("a.example/%4", "invalid URL escape \"%4\""),
            ("a%41.example", "invalid URL escape \"%41\""),
        ] {
            assert!(key(bad).unwrap_err().message().ends_with(why), "{bad}");
        }
    }

    #[test]
    fn given_a_saved_config_it_loads_the_same_and_only_the_owner_can_read_it() {
        let dir = temp_dir("config");
        std::fs::write(
            dir.join("config.yml"),
            "browser: firefox -P x\ncheck_update: no\n",
        )
        .unwrap();
        let mut c = Config::load_from(dir.join("nested")).unwrap();
        c.prefs = read_yaml(&dir.join("config.yml"), read_preferences).unwrap();
        let mut host = entry("[::1]:80", "http://[::1]:80", &["~/w/**", "/a: b/*"]);
        host.user = "123".into();
        c.set_host(host);
        c.set_host(entry("a.example", "https://a.example", &[]));
        c.save().unwrap();
        let back = Config::load_from(dir.join("nested")).unwrap();
        assert_eq!(back.hosts, c.hosts);
        assert_eq!(back.default_host, "[::1]:80");
        assert_eq!(back.prefs, c.prefs);
        assert_eq!(back.prefs.check_update, Some(false));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(dir.join("nested")), 0o700);
            assert_eq!(mode(dir.join("nested/hosts.yml")), 0o600);
        }
        let left: Vec<_> = std::fs::read_dir(dir.join("nested")).unwrap().collect();
        assert_eq!(left.len(), 2, "a temporary file was left behind");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn given_a_file_of_another_shape_it_fails_without_quoting_it() {
        let dir = temp_dir("shape");
        let file = dir.join("credentials.yml");
        for text in ["- perm-s3cret\n", "a: [perm-s3cret]\n", "a: 'perm-s3cret\n"] {
            std::fs::write(&file, text).unwrap();
            let store = Store { file: file.clone() };
            let e = store.read().unwrap_err();
            assert!(e.message().starts_with("invalid "), "{}", e.message());
            assert!(!e.message().contains("s3cret"), "{}", e.message());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn given_host_spellings_one_host_has_one_key() {
        for (input, key) in [
            ("Acme.YouTrack.cloud", "acme.youtrack.cloud"),
            ("https://acme.youtrack.cloud:443/", "acme.youtrack.cloud"),
            (
                "http://tools.acme.com:8080/youtrack/api/",
                "tools.acme.com:8080/youtrack",
            ),
            ("https://bücher.example", "xn--bcher-kva.example"),
            ("http://[0:0:0:0:0:0:0:1]:8080", "[::1]:8080"),
        ] {
            assert_eq!(Host::parse(input).unwrap().key, key);
        }
        for bad in ["", "ftp://a", "https://", "u:p@a", "a b", "a_b", "a:x"] {
            assert!(
                matches!(Host::parse(bad), Err(Fault::Usage { .. })),
                "{bad}"
            );
        }
    }

    #[test]
    fn given_a_name_that_only_looks_like_loopback_it_is_not() {
        let loopback = |s: &str| Host::parse(s).unwrap().is_loopback();
        assert!(loopback("http://127.0.0.1:80") && loopback("http://[::1]"));
        assert!(loopback("http://yt.localhost:8080/x"));
        assert!(!loopback("http://127.evil.example") && !loopback("http://10.0.0.1"));
    }

    #[test]
    fn given_times_as_go_writes_them_it_reads_them() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        let ms = parse_rfc3339("2026-12-24T10:20:30.123456789-03:00").unwrap();
        assert_eq!(
            (rfc3339(ms).as_str(), ms % 1000),
            ("2026-12-24T13:20:30Z", 123)
        );
        assert_eq!(parse_rfc3339("yesterday"), None);
    }

    #[test]
    fn given_the_project_cache_old_and_future_answers_are_unknown() {
        let dir = temp_dir("projects");
        let cache = ProjectCache {
            file: dir.join("projects.json"),
        };
        let now = 1_800_000_000_000;
        cache.store("https://a.example", "APP", true, now);
        cache.store("https://b.example", "APP", false, now);
        assert_eq!(cache.lookup("https://a.example", "APP", now), Some(true));
        assert_eq!(cache.lookup("https://b.example", "APP", now), Some(false));
        assert_eq!(cache.lookup("https://a.example", "NSR", now), None);
        let late = now + PROJECT_TTL_MS + 1;
        assert_eq!(cache.lookup("https://a.example", "APP", late), None);
        assert_eq!(cache.lookup("https://a.example", "APP", now - 5000), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A server that lists `project` and answers 404 to everything else, and the paths it got.
    fn server(project: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let key = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(Mutex::new(vec![]));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut head = vec![];
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    head.push(byte[0]);
                }
                let head = String::from_utf8(head).unwrap();
                let path = head.split(' ').nth(1).unwrap_or_default().to_string();
                let (status, body) = match () {
                    () if !path.starts_with("/api/admin/projects") => {
                        ("404 Not Found", "{}".into())
                    }
                    () if path.contains("$skip=0") => {
                        ("200 OK", format!("[{{\"shortName\":\"{project}\"}}]"))
                    }
                    () => ("200 OK", "[]".into()),
                };
                log.lock().unwrap().push(path);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (key, seen)
    }

    /// Which host each run of a command about APP-1 reached, and its result. The tokens are in
    /// credentials.yml of a private directory and the keyring's bus address leads nowhere.
    fn issue_run(
        app: &App,
        c: &Config,
        write: bool,
        owner: Option<&str>,
    ) -> (Vec<String>, Result<()>) {
        let mut ran = vec![];
        let done = app.with_issue_host_in(c, "app-1", "", write, |client, host| {
            ran.push(host.key.clone());
            if owner == Some(host.key.as_str()) {
                return Ok(());
            }
            client.call("GET", "/api/issues/APP-1", None).map(|_| ())
        });
        (ran, done)
    }

    #[test]
    fn given_an_issue_key_of_another_host_the_command_goes_to_the_host_that_owns_it() {
        let dir = temp_dir("issue-host");
        // The only test that reads the environment these change.
        // SAFETY: no other test thread reads or writes these variables while it runs: std's own
        // reads take the same lock, and nothing here calls C code that reads the environment.
        unsafe {
            std::env::set_var("YTRACK_CACHE_DIR", dir.join("cache"));
            std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
            for name in [
                "YTRACK_HOST",
                "YTRACK_TOKEN",
                "YTRACK_TIMEOUT",
                "YTRACK_DEBUG",
            ] {
                std::env::remove_var(name);
            }
        }
        let forget = || std::fs::remove_dir_all(dir.join("cache")).unwrap_or_default();
        let app = App {
            io: Io::system(),
            version: "test",
            host_flag: String::new(),
            debug: false,
        };
        let ((home, _), (work, work_seen), (third, _)) =
            (server("HOME"), server("APP"), server("APP"));
        let config = |hosts: &[(&str, &[&str])]| {
            let mut c = Config {
                dir: dir.clone(),
                ..Config::default()
            };
            let mut tokens = String::new();
            for (key, paths) in hosts {
                c.set_host(entry(key, &format!("http://{key}"), paths));
                tokens += &format!("{key}: perm-{key}\n");
            }
            std::fs::write(dir.join("credentials.yml"), tokens).unwrap();
            c
        };

        // A read: the picked host's 404 starts the lookup; the cache answers the next time.
        let c = config(&[(&home, &[]), (&work, &[])]);
        let (ran, done) = issue_run(&app, &c, false, Some(&work));
        assert!(done.is_ok());
        assert_eq!(ran, [home.as_str(), &work]);
        let (ran, _) = issue_run(&app, &c, false, Some(&work));
        assert_eq!(ran, [work.as_str()]);

        // A write never reaches the host that lacks the project.
        forget();
        let (ran, done) = issue_run(&app, &c, true, Some(&work));
        assert!(done.is_ok());
        assert_eq!(ran, [work.as_str()]);

        // Two owners are named, not picked.
        forget();
        let c = config(&[(&home, &[]), (&work, &[]), (&third, &[])]);
        let (ran, done) = issue_run(&app, &c, false, None);
        assert_eq!(ran, [home.as_str()]);
        let msg = done.unwrap_err().message().to_string();
        let mut owners = [work.clone(), third.clone()];
        owners.sort();
        let want = format!("; try --host {} or --host {}", owners[0], owners[1]);
        assert!(msg.ends_with(&want), "{msg}");
        assert!(msg.contains(&format!("from {home} (chosen as the default host)")));

        // A host tied to other folders is neither asked nor named.
        forget();
        work_seen.lock().unwrap().clear();
        let c = config(&[(&home, &[]), (&work, &["/nowhere/**"])]);
        let (ran, done) = issue_run(&app, &c, false, None);
        assert_eq!(ran, [home.as_str()]);
        let msg = done.unwrap_err().message().to_string();
        assert!(msg.ends_with(PICK_HINT) && !msg.contains(&work), "{msg}");
        assert!(work_seen.lock().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
