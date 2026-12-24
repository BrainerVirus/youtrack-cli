//! state.yml: the release cache, the notices shown and the background upgrade's outcome. Go
//! installs read and write the same file.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use saphyr::{LoadableYamlNode, MarkedYaml, Scalar, YamlData};

use super::release::{Release, ReleaseError};
use super::stamp::Stamp;
use super::version::{is_release, newer};
use crate::config::{env, write_file_atomic};
use crate::fault::Fault;

const DAY: Duration = Duration::from_secs(24 * 3600);

/// How long a release check is reused before asking again.
pub const CHECK_INTERVAL: Duration = DAY;
/// The least age of a release the background upgrade installs, so a broken one can be pulled first.
pub const SOAK_PERIOD: Duration = DAY;
/// The least time between two background upgrade starts, so a child that dies before it records
/// anything is not restarted on every run.
const SPAWN_INTERVAL: Duration = Duration::from_secs(3600);
const MAX_ERROR: usize = 500;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub checked_at: Stamp,
    pub latest_version: String,
    pub latest_url: String,
    pub latest_published_at: Stamp,
    pub notified_at: Stamp,
    pub notified_version: String,
    pub auto: Auto,
}

/// What the background upgrade remembers between runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Auto {
    pub started_at: Stamp,
    /// The last background upgrade that worked, and whether a terminal was told.
    pub from: String,
    pub to: String,
    pub upgraded_at: Stamp,
    pub announced: bool,
    /// The last failure since then, how many in a row, and when it may try again.
    pub failed_version: String,
    pub failed_at: Stamp,
    pub error: String,
    pub failures: i64,
    pub retry_at: Stamp,
}

/// $XDG_STATE_HOME/ytrack, %LocalAppData%\ytrack on Windows, else ~/.local/state/ytrack.
pub fn state_dir() -> crate::fault::Result<PathBuf> {
    let xdg = env("XDG_STATE_HOME");
    if !xdg.is_empty() {
        return Ok(Path::new(&xdg).join("ytrack"));
    }
    let local = env("LocalAppData");
    if cfg!(windows) && !local.is_empty() {
        return Ok(Path::new(&local).join("ytrack"));
    }
    let (var, unset) = if cfg!(windows) {
        ("USERPROFILE", "%userprofile%")
    } else {
        ("HOME", "$HOME")
    };
    match env(var).as_str() {
        "" => Err(Fault::Other(format!(
            "cannot locate the state directory: {unset} is not defined"
        ))),
        home => Ok(Path::new(home).join(".local/state/ytrack")),
    }
}

pub fn state_path() -> crate::fault::Result<PathBuf> {
    Ok(state_dir()?.join("state.yml"))
}

/// A scalar as yaml.v3 sees it before it knows the type it is for.
enum Value {
    Null,
    /// As written, so 1.10 stays 1.10.
    Plain(String),
    /// Quoted, a block or !!binary: a string whatever it looks like.
    Text(String),
}

/// The entries of a mapping. A value Go cannot read into its field makes the whole file unreadable,
/// as in Go: that is what None means below.
struct Fields<'a, 'y> {
    entries: Vec<(String, &'a MarkedYaml<'y>)>,
    source: &'a [char],
}

impl<'a, 'y> Fields<'a, 'y> {
    fn of(y: &'a MarkedYaml<'y>, source: &'a [char]) -> Option<Fields<'a, 'y>> {
        let mut fields = Fields {
            entries: vec![],
            source,
        };
        if !matches!(y.data, YamlData::Value(Scalar::Null)) {
            fields.add(y)?;
        }
        Some(fields)
    }

    /// Adds a mapping's entries, then those it merges in with "<<" and does not have itself.
    fn add(&mut self, y: &'a MarkedYaml<'y>) -> Option<()> {
        let YamlData::Mapping(map) = &y.data else {
            return None;
        };
        let mut merged = None;
        for (key, value) in map {
            let YamlData::Value(Scalar::String(name)) = &key.data else {
                continue;
            };
            if name == "<<" && self.slice(key.span.start.index(), key.span.end.index()) == "<<" {
                merged = Some(value);
            } else if !self.entries.iter().any(|(n, _)| n == name) {
                self.entries.push((name.to_string(), value));
            }
        }
        match merged.map(|m| (m, &m.data)) {
            None => Some(()),
            Some((_, YamlData::Sequence(all))) => all.iter().try_for_each(|m| self.add(m)),
            Some((one, _)) => self.add(one),
        }
    }

    fn slice(&self, from: usize, to: usize) -> String {
        self.source
            .get(from..to)
            .unwrap_or_default()
            .iter()
            .collect()
    }

    fn get(&self, key: &str) -> Option<Value> {
        let Some((_, value)) = self.entries.iter().find(|(n, _)| n == key) else {
            return Some(Value::Null);
        };
        let raw = self.slice(value.span.start.index(), value.span.end.index());
        // The place of a value includes its tag and anchor.
        let (mut raw, mut binary) = (raw.trim_end(), false);
        while raw.starts_with(['!', '&']) {
            let (property, rest) = raw.split_once(char::is_whitespace).unwrap_or((raw, ""));
            binary |= property == "!!binary";
            raw = rest.trim_start();
        }
        // yaml.v3 writes a string that is not UTF-8 this way, such as an error cut in a letter.
        if binary {
            let encoded: String = match &value.data {
                YamlData::Value(Scalar::String(s)) => s.split_whitespace().collect(),
                _ => raw.split_whitespace().collect(),
            };
            let data = BASE64_STANDARD.decode(encoded).ok()?;
            return Some(Value::Text(String::from_utf8_lossy(&data).into_owned()));
        }
        Some(match &value.data {
            YamlData::Value(Scalar::Null) => Value::Null,
            YamlData::Value(Scalar::String(s)) if raw == s => Value::Plain(raw.into()),
            YamlData::Value(Scalar::String(s)) => Value::Text(s.to_string()),
            // The place of an alias, not of what it stands for.
            YamlData::Value(Scalar::Integer(n)) if raw.starts_with('*') => {
                Value::Plain(n.to_string())
            }
            YamlData::Value(Scalar::FloatingPoint(n)) if raw.starts_with('*') => {
                Value::Plain(n.to_string())
            }
            YamlData::Value(Scalar::Boolean(b)) if raw.starts_with('*') => {
                Value::Plain(b.to_string())
            }
            YamlData::Value(_) => Value::Plain(raw.into()),
            _ => return None,
        })
    }

    fn text(&self, key: &str) -> Option<String> {
        Some(match self.get(key)? {
            Value::Null => String::new(),
            Value::Plain(s) | Value::Text(s) => s,
        })
    }

    fn time(&self, key: &str) -> Option<Stamp> {
        match self.get(key)? {
            Value::Null => Some(Stamp::default()),
            Value::Plain(s) | Value::Text(s) => Stamp::parse(&s),
        }
    }

    fn flag(&self, key: &str) -> Option<bool> {
        match self.get(key)? {
            Value::Null => Some(false),
            Value::Plain(s) => boolean(&s),
            Value::Text(_) => None,
        }
    }

    fn number(&self, key: &str) -> Option<i64> {
        match self.get(key)? {
            Value::Null => Some(0),
            Value::Plain(s) => integer(&s),
            Value::Text(_) => None,
        }
    }
}

/// The booleans yaml.v3 reads into a bool, with YAML 1.1's yes, no, on and off.
pub fn boolean(s: &str) -> Option<bool> {
    match s {
        "true" | "True" | "TRUE" | "y" | "Y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => {
            Some(true)
        }
        "false" | "False" | "FALSE" | "n" | "N" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => {
            Some(false)
        }
        _ => None,
    }
}

/// What yaml.v3 stores in an int: any of Go's integer forms, or a number cut to one.
fn integer(s: &str) -> Option<i64> {
    let s = s.replace('_', "");
    let (sign, digits) = match s.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", s.strip_prefix('+').unwrap_or(&s)),
    };
    let lower = digits.to_ascii_lowercase();
    let (radix, digits) = match (lower.get(..2), digits.strip_prefix('0')) {
        (Some("0x"), _) => (16, &lower[2..]),
        (Some("0o"), _) => (8, &lower[2..]),
        (Some("0b"), _) => (2, &lower[2..]),
        (_, Some(octal)) if !octal.is_empty() => (8, octal),
        _ => (10, digits),
    };
    let whole = digits.starts_with(|c: char| c.is_digit(radix));
    if whole && let Ok(n) = i64::from_str_radix(&format!("{sign}{digits}"), radix) {
        return Some(n);
    }
    let number = s.contains(|c: char| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c));
    let n: f64 = s.parse().ok().filter(|_| number)?;
    (n <= i64::MAX as f64).then_some(n as i64)
}

fn from_yaml(y: &Fields) -> Option<State> {
    let auto = y.entries.iter().find(|(n, _)| n == "auto_upgrade");
    let a = match auto {
        Some((_, value)) => Fields::of(value, y.source)?,
        None => Fields {
            entries: vec![],
            source: y.source,
        },
    };
    Some(State {
        checked_at: y.time("checked_at")?,
        latest_version: y.text("latest_version")?,
        latest_url: y.text("latest_url")?,
        latest_published_at: y.time("latest_published_at")?,
        notified_at: y.time("notified_at")?,
        notified_version: y.text("notified_version")?,
        auto: Auto {
            started_at: a.time("started_at")?,
            from: a.text("from")?,
            to: a.text("to")?,
            upgraded_at: a.time("upgraded_at")?,
            announced: a.flag("announced")?,
            failed_version: a.text("failed_version")?,
            failed_at: a.time("failed_at")?,
            error: a.text("error")?,
            failures: a.number("failures")?,
            retry_at: a.time("retry_at")?,
        },
    })
}

/// `s` as yaml.v3 writes it, for the strings this file has: versions, URLs and error messages. A
/// word that YAML could take for something else is always quoted, which Go reads the same.
fn scalar(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '/' | ':' | '_');
    if is_release(s) || (s.starts_with("https://") && s.chars().all(safe) && !s.ends_with(':')) {
        return s.into();
    }
    // yaml.v3 refuses these in a file, or folds them.
    let odd = |c: char| {
        c.is_control()
            || c as u32 > 0xffff
            || matches!(
                c,
                '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
            )
    };
    let words = s.contains(' ') && s.trim() == s && s.starts_with(|c: char| c.is_alphabetic());
    if words && !s.contains(odd) {
        return if s.contains(": ") || s.contains(" #") || s.ends_with(':') {
            format!("'{}'", s.replace('\'', "\'\'"))
        } else {
            s.into()
        };
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\u{1b}' => out.push_str("\\e"),
            c if !odd(c) => out.push(c),
            c if (c as u32) < 0x100 => out.push_str(&format!("\\x{:02X}", c as u32)),
            c if (c as u32) < 0x1_0000 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push_str(&format!("\\U{:08X}", c as u32)),
        }
    }
    out + "\""
}

/// The state file as last read, so a run reads it once unless another ytrack changes it.
pub struct Cached {
    pub path: PathBuf,
    pub known: State,
    mark: Option<(SystemTime, u64)>,
}

impl Cached {
    pub fn read(path: PathBuf) -> Cached {
        // The mark first: a change after it makes `follow` read again.
        let mark = mark(&path);
        let known = match mark {
            Some(_) => State::read(&path),
            None => State::default(),
        };
        Cached { path, known, mark }
    }

    /// Reads the file again if it changed.
    pub fn follow(&mut self) {
        let mark = mark(&self.path);
        if mark != self.mark {
            (self.known, self.mark) = (State::read(&self.path), mark);
        }
    }

    pub fn update(&mut self, change: impl FnOnce(&mut State)) {
        self.known = State::update(&self.path, change);
        self.mark = mark(&self.path);
    }
}

fn mark(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl State {
    fn parse(text: &str) -> Option<State> {
        let docs = MarkedYaml::load_from_str(text).ok()?;
        let chars: Vec<char> = text.chars().collect();
        match docs.first() {
            Some(doc) => from_yaml(&Fields::of(doc, &chars)?),
            None => Some(State::default()),
        }
    }

    /// A missing or unreadable file is an empty state.
    pub fn read(path: &Path) -> State {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| State::parse(&text))
            .unwrap_or_default()
    }

    fn to_yaml(&self) -> String {
        let mut out = format!("checked_at: {}\n", self.checked_at.rfc3339_nano());
        let mut put = |key: &str, value: String| {
            if !value.is_empty() {
                out.push_str(&format!("{key}: {value}\n"));
            }
        };
        let str = |s: &str| {
            if s.is_empty() {
                String::new()
            } else {
                scalar(s)
            }
        };
        let at = |t: &Stamp| {
            if t.is_zero() {
                String::new()
            } else {
                t.rfc3339_nano()
            }
        };
        put("latest_version", str(&self.latest_version));
        put("latest_url", str(&self.latest_url));
        put("latest_published_at", at(&self.latest_published_at));
        put("notified_at", at(&self.notified_at));
        put("notified_version", str(&self.notified_version));
        let a = &self.auto;
        if *a != Auto::default() {
            put("auto_upgrade", "\n    ".into());
            out.truncate(out.trim_end().len());
            out.push('\n');
            let mut put = |key: &str, value: String| {
                if !value.is_empty() {
                    out.push_str(&format!("    {key}: {value}\n"));
                }
            };
            put("started_at", at(&a.started_at));
            put("from", str(&a.from));
            put("to", str(&a.to));
            put("upgraded_at", at(&a.upgraded_at));
            put(
                "announced",
                if a.announced {
                    "true".into()
                } else {
                    String::new()
                },
            );
            put("failed_version", str(&a.failed_version));
            put("failed_at", at(&a.failed_at));
            put("error", str(&a.error));
            put(
                "failures",
                if a.failures != 0 {
                    a.failures.to_string()
                } else {
                    String::new()
                },
            );
            put("retry_at", at(&a.retry_at));
        }
        out
    }

    /// Applies `change` to the state at `path`. Best effort: a directory that cannot be written
    /// only means the next run checks again.
    pub fn update(path: &Path, change: impl FnOnce(&mut State)) -> State {
        let mut s = State::read(path);
        change(&mut s);
        let _ = write_file_atomic(path, s.to_yaml().as_bytes());
        s
    }

    /// Records a check, also a failed one, so an offline machine asks once a day and keeps the
    /// release it knew.
    pub fn record_check(&mut self, latest: &Result<Release, ReleaseError>, now: Stamp) {
        self.checked_at = now.local();
        if let Ok(rel) = latest
            && rel.stable()
        {
            self.set_latest(rel);
        }
    }

    /// Whether a background upgrade worked that no terminal was told about.
    pub fn upgrade_to_announce(&self) -> bool {
        !self.auto.to.is_empty() && !self.auto.announced
    }

    /// Whether the last check is old enough for a new one to go to the network.
    pub fn check_due(&self, now: &Stamp) -> bool {
        self.checked_at.is_zero()
            || self.checked_at.after(now)
            || now.at_least_since(&self.checked_at, CHECK_INTERVAL)
    }

    /// Caches the latest release. One without a publication time (read from the releases page)
    /// keeps the time cached for the same version; a new one waits for a check that knows it.
    pub fn set_latest(&mut self, rel: &Release) {
        if !rel.published_at.is_zero() {
            self.latest_published_at = rel.published_at;
        } else if self.latest_version != rel.version() {
            self.latest_published_at = Stamp::default();
        }
        self.latest_version = rel.version().into();
        self.latest_url.clone_from(&rel.url);
    }

    /// Whether a newer release is cached that was not announced within the check interval.
    pub fn notice_due(&self, current: &str, now: &Stamp) -> bool {
        let told = self.notified_version == self.latest_version
            && !self.notified_at.is_zero()
            && !self.notified_at.after(now)
            && !now.at_least_since(&self.notified_at, CHECK_INTERVAL);
        newer(&self.latest_version, current) && !told
    }

    /// Whether the cache calls for a background upgrade of `current`.
    pub fn auto_due(&self, current: &str, now: &Stamp) -> bool {
        let started = &self.auto.started_at;
        is_release(current)
            && newer(&self.latest_version, current)
            && soaked(&self.latest_published_at, now)
            && !self.auto.backing_off(now)
            && (started.is_zero()
                || started.after(now)
                || now.at_least_since(started, SPAWN_INTERVAL))
    }
}

/// An unknown publication time is not soaked.
pub fn soaked(published: &Stamp, now: &Stamp) -> bool {
    !published.is_zero() && now.at_least_since(published, SOAK_PERIOD)
}

/// The wait after the nth failure in a row: 1 day, 2, 4, then 8.
fn backoff(failures: i64) -> Duration {
    DAY * (1 << failures.saturating_sub(1).clamp(0, 3))
}

impl Auto {
    pub fn backing_off(&self, now: &Stamp) -> bool {
        !self.retry_at.is_zero() && self.retry_at.after(now)
    }

    pub fn record_failure(&mut self, version: &str, error: &str, now: Stamp) {
        let mut msg = error.split_whitespace().collect::<Vec<_>>().join(" ");
        if msg.len() > MAX_ERROR {
            msg.truncate(msg.floor_char_boundary(MAX_ERROR));
            msg.push('…');
        }
        self.failures = self.failures.saturating_add(1);
        self.failed_version = version.into();
        self.failed_at = now;
        self.error = msg;
        self.retry_at = now.plus(backoff(self.failures));
    }

    /// Clears any failure. A background upgrade is kept, to be announced once.
    pub fn record_success(&mut self, from: &str, to: &str, now: Stamp, background: bool) {
        *self = Auto {
            started_at: self.started_at,
            ..Auto::default()
        };
        if background {
            (self.from, self.to, self.upgraded_at) = (from.into(), to.into(), now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by internal/update.WriteState.
    const GO: &str = "checked_at: 2026-12-24T10:11:12.123456789-03:00
latest_version: 0.11.0
latest_url: https://github.com/BrainerVirus/youtrack-cli/releases/tag/v0.11.0
latest_published_at: 2026-12-23T10:00:00Z
notified_at: 2026-12-24T10:11:12.123456789-03:00
notified_version: 0.11.0
auto_upgrade:
    started_at: 2026-12-24T10:11:12.123456789-03:00
    from: 0.10.0
    to: 0.10.1
    upgraded_at: 2026-12-20T10:00:00Z
    announced: true
    failed_version: 0.11.0
    failed_at: 2026-12-24T10:00:00-03:00
    error: 'downloading x: HTTP 502 # \"é\"'
    failures: 2
    retry_at: 2026-12-26T10:00:00-03:00
";

    fn state(yaml: &str) -> Option<State> {
        State::parse(yaml)
    }

    fn at(s: &str) -> Stamp {
        Stamp::parse(s).unwrap()
    }

    #[test]
    fn given_a_state_go_wrote_it_reads_every_field() {
        let s = state(GO).unwrap();
        assert_eq!(s.latest_published_at, at("2026-12-23T10:00:00Z"));
        assert_eq!(s.auto.error, "downloading x: HTTP 502 # \"é\"");
        assert_eq!((s.auto.failures, s.auto.announced), (2, true));
        assert_eq!(s.to_yaml().lines().count(), GO.lines().count());
        for line in GO.lines() {
            assert!(s.to_yaml().lines().any(|l| l == line), "{line}");
        }
        assert_eq!(state(&s.to_yaml()), Some(s));
    }

    #[test]
    fn given_hostile_error_text_it_survives_a_round_trip() {
        let mut s = State::default();
        for error in [
            "yes",
            "12",
            "a: b # c",
            "\u{1b}[31m\u{7f}\u{85}é🚀\"\\",
            "- x",
            "0x1f",
        ] {
            s.auto.error = error.into();
            assert_eq!(state(&s.to_yaml()), Some(s.clone()), "{error:?}");
        }
    }

    #[test]
    fn given_a_field_of_another_type_it_is_an_empty_state() {
        assert_eq!(state("checked_at: soon\nlatest_version: 1.0.0\n"), None);
        assert_eq!(state("auto_upgrade: 3\n"), None);
        assert_eq!(
            state("latest_version: null\nnew_field: 1\n"),
            Some(State::default())
        );
    }

    #[test]
    fn given_values_only_go_accepts_it_reads_them_as_go() {
        let s = state(
            "base: &b {latest_version: 9.9.9, notified_version: 1.10}\n<<: *b\n\
             latest_version: 0x10\nlatest_url: yes\nchecked_at: 2026-12-24\n\
             auto_upgrade:\n    <<: [{to: 1.0, from: a}, {from: b, failures: 7}]\n    \
             failures: 2.0\n    announced: on\n    error: !!binary Y2Fmww==\n",
        )
        .unwrap();
        assert_eq!(s.latest_version, "0x10");
        assert_eq!(s.notified_version, "1.10");
        assert_eq!(s.latest_url, "yes");
        assert_eq!(s.checked_at, at("2026-12-24T00:00:00Z"));
        assert_eq!((&*s.auto.to, &*s.auto.from), ("1.0", "a"));
        assert_eq!((s.auto.failures, s.auto.announced), (2, true));
        assert_eq!(s.auto.error, "caf\u{fffd}");
        let long = state(
            "auto_upgrade:\n    error: !!binary |\n        Y2Fm\n        ww==\n    from: &v 1.10\n    to: *v\n",
        );
        let long = long.unwrap().auto;
        assert_eq!((&*long.error, &*long.from), ("caf\u{fffd}", "1.10"));
    }

    #[test]
    fn given_a_number_it_reads_the_forms_of_yaml_v3() {
        let read = |s| integer(s);
        assert_eq!(read("2.0"), Some(2));
        assert_eq!(read("-1.5e1"), Some(-15));
        assert_eq!(read("1_000"), Some(1000));
        assert_eq!(
            [read("0x1F"), read("0o17"), read("017"), read("-0b11")],
            [Some(31), Some(15), Some(15), Some(-3)]
        );
        assert_eq!(read("089"), Some(89));
        for s in ["", "two", ".inf", "nan", "1e30", "0x", "-"] {
            assert_eq!(read(s), None, "{s}");
        }
    }

    #[test]
    fn given_a_clock_that_was_set_back_times_in_the_future_do_not_count() {
        let (now, future) = (at("2026-12-24T10:00:00Z"), at("2026-12-25T10:00:00Z"));
        let mut s = State {
            checked_at: future,
            latest_version: "0.11.0".into(),
            latest_published_at: at("2026-12-01T10:00:00Z"),
            notified_at: future,
            notified_version: "0.11.0".into(),
            ..State::default()
        };
        s.auto.started_at = future;
        assert!(s.check_due(&now) && s.notice_due("0.10.1", &now) && s.auto_due("0.10.1", &now));
        s.checked_at = at("2026-12-24T09:00:00Z");
        assert!(!s.check_due(&now));
    }

    #[test]
    fn given_a_second_release_on_the_same_day_it_is_announced_too() {
        let now = at("2026-12-24T10:00:00Z");
        let s = State {
            latest_version: "0.12.0".into(),
            notified_at: at("2026-12-24T09:00:00Z"),
            notified_version: "0.11.0".into(),
            ..State::default()
        };
        assert!(s.notice_due("0.10.1", &now));
    }

    #[test]
    fn given_a_success_it_keeps_only_when_the_last_upgrade_started() {
        let started = at("2026-12-24T09:59:00Z");
        let mut a = Auto {
            started_at: started,
            error: "x".into(),
            ..Auto::default()
        };
        a.record_success("0.10.1", "0.11.0", at("2026-12-24T10:00:00Z"), false);
        let kept = Auto {
            started_at: started,
            ..Auto::default()
        };
        assert_eq!(a, kept);
    }

    #[test]
    fn given_a_long_error_it_is_cut_at_500_bytes_between_letters() {
        let mut a = Auto::default();
        a.record_failure("0.11.0", &"é".repeat(300), at("2026-12-24T10:00:00Z"));
        assert_eq!(a.error, "é".repeat(250) + "…");
        a.record_failure(
            "0.11.0",
            &format!("a{}", "é".repeat(300)),
            at("2026-12-24T10:00:00Z"),
        );
        assert_eq!(a.error, format!("a{}…", "é".repeat(249)));
        a.record_failure("0.11.0", &"a".repeat(500), at("2026-12-24T10:00:00Z"));
        assert_eq!(a.error, "a".repeat(500));
    }

    #[test]
    fn given_repeated_failures_it_waits_1_2_4_then_8_days() {
        let now = at("2026-12-24T10:00:00Z");
        let mut a = Auto::default();
        for days in [1, 2, 4, 8, 8] {
            a.record_failure("0.11.0", "no\n network", now);
            let end = now.plus(DAY * days);
            assert_eq!(a.retry_at, end);
            assert!(a.backing_off(&now) && !a.backing_off(&end));
        }
        assert_eq!(a.error, "no network");
        a.record_success("0.10.1", "0.11.0", now, true);
        assert!(!a.backing_off(&now) && a.failures == 0 && a.to == "0.11.0" && !a.announced);
    }

    #[test]
    fn given_a_cached_release_the_background_upgrade_waits_for_soak_and_spawn_interval() {
        let now = at("2026-12-24T10:00:00Z");
        let mut s = State {
            latest_version: "0.11.0".into(),
            latest_published_at: at("2026-12-23T10:00:01Z"),
            ..State::default()
        };
        assert!(!s.auto_due("0.10.1", &now), "a second short of a day");
        s.latest_published_at = at("2026-12-23T10:00:00Z");
        assert!(s.auto_due("0.10.1", &now));
        assert!(!s.auto_due("0.11.0", &now) && !s.auto_due("0.10.1-3-gabc1234", &now));
        s.auto.started_at = at("2026-12-24T09:00:01Z");
        assert!(!s.auto_due("0.10.1", &now));
        s.auto.started_at = at("2026-12-24T09:00:00Z");
        assert!(s.auto_due("0.10.1", &now));
        s.auto.retry_at = at("2026-12-24T10:00:01Z");
        assert!(!s.auto_due("0.10.1", &now));
        s.auto.retry_at = Stamp::default();
        s.latest_published_at = Stamp::default();
        assert!(!s.auto_due("0.10.1", &now), "unknown publication time");
    }

    #[test]
    fn given_a_cached_release_it_is_announced_once_a_day() {
        let now = at("2026-12-24T10:00:00Z");
        let mut s = State {
            latest_version: "0.11.0".into(),
            ..State::default()
        };
        assert!(s.notice_due("0.10.1", &now) && !s.notice_due("0.11.0", &now));
        (s.notified_at, s.notified_version) = (at("2026-12-24T09:00:00Z"), "0.11.0".into());
        assert!(!s.notice_due("0.10.1", &now));
        s.notified_at = at("2026-12-23T10:00:00Z");
        assert!(s.notice_due("0.10.1", &now));
    }

    #[test]
    fn given_a_release_without_a_time_it_keeps_the_cached_one_of_that_version() {
        let published = at("2026-12-23T10:00:00Z");
        let mut s = State {
            latest_version: "0.11.0".into(),
            latest_published_at: published,
            ..State::default()
        };
        let mut rel = Release::named("v0.11.0");
        s.set_latest(&rel);
        assert_eq!(s.latest_published_at, published);
        rel = Release::named("v0.12.0");
        s.set_latest(&rel);
        assert!(s.latest_published_at.is_zero());
    }
}
