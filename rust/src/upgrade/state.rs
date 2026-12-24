//! state.yml: the release cache, the notices shown and the background upgrade's outcome. Go
//! installs read and write the same file.

use std::path::{Path, PathBuf};
use std::time::Duration;

use saphyr::{LoadableYamlNode, Scalar, Yaml};

use super::files::write_atomic;
use super::release::Release;
use super::stamp::Stamp;
use super::version::{is_release, newer};
use crate::config::env;
use crate::fault::{Fault, Result};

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
    pub failures: u32,
    pub retry_at: Stamp,
}

/// $XDG_STATE_HOME/ytrack, %LocalAppData%\ytrack on Windows, else ~/.local/state/ytrack.
pub fn state_dir() -> Result<PathBuf> {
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

pub fn state_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("state.yml"))
}

/// The value under `key`; None when it has another type, which makes the file unreadable, as in Go.
fn field<T: Default>(y: &Yaml, key: &str, read: impl FnOnce(&Yaml) -> Option<T>) -> Option<T> {
    match y.as_mapping_get(key) {
        None => Some(T::default()),
        Some(v) if v.is_null() => Some(T::default()),
        Some(v) => read(v),
    }
}

fn text(y: &Yaml, key: &str) -> Option<String> {
    field(y, key, |v| match v {
        Yaml::Value(Scalar::String(s)) => Some(s.to_string()),
        Yaml::Value(Scalar::Integer(n)) => Some(n.to_string()),
        Yaml::Value(Scalar::FloatingPoint(n)) => Some(n.to_string()),
        Yaml::Value(Scalar::Boolean(b)) => Some(b.to_string()),
        _ => None,
    })
}

fn time(y: &Yaml, key: &str) -> Option<Stamp> {
    field(y, key, |v| Stamp::parse(v.as_str()?))
}

/// The booleans yaml.v3 reads into a bool, with YAML 1.1's yes, no, on and off.
pub fn boolean(v: &Yaml) -> Option<bool> {
    match v.as_str() {
        Some("y" | "Y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON") => Some(true),
        Some("n" | "N" | "no" | "No" | "NO" | "off" | "Off" | "OFF") => Some(false),
        _ => v.as_bool(),
    }
}

fn from_yaml(y: &Yaml) -> Option<State> {
    let none = Yaml::Value(Scalar::Null);
    let a = y.as_mapping_get("auto_upgrade").unwrap_or(&none);
    if !(y.is_mapping() || y.is_null()) || !(a.is_mapping() || a.is_null()) {
        return None;
    }
    Some(State {
        checked_at: time(y, "checked_at")?,
        latest_version: text(y, "latest_version")?,
        latest_url: text(y, "latest_url")?,
        latest_published_at: time(y, "latest_published_at")?,
        notified_at: time(y, "notified_at")?,
        notified_version: text(y, "notified_version")?,
        auto: Auto {
            started_at: time(a, "started_at")?,
            from: text(a, "from")?,
            to: text(a, "to")?,
            upgraded_at: time(a, "upgraded_at")?,
            announced: field(a, "announced", boolean)?,
            failed_version: text(a, "failed_version")?,
            failed_at: time(a, "failed_at")?,
            error: text(a, "error")?,
            failures: field(a, "failures", |v| v.as_integer()?.try_into().ok())?,
            retry_at: time(a, "retry_at")?,
        },
    })
}

/// A YAML scalar that yaml.v3 and saphyr both read back as this string.
fn scalar(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '/' | ':' | '_');
    if is_release(s) || (s.starts_with("https://") && s.chars().all(safe) && !s.ends_with(':')) {
        return s.into();
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            ' '..='~' => out.push(c),
            // Escaped, because yaml.v3 refuses a file with a raw control character in it.
            c => out.push_str(&format!("\\U{:08X}", c as u32)),
        }
    }
    out + "\""
}

impl State {
    /// A missing or unreadable file is an empty state.
    pub fn read(path: &Path) -> State {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| {
                let docs = Yaml::load_from_str(&text).ok()?;
                docs.first().map_or(Some(State::default()), from_yaml)
            })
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
                if a.failures > 0 {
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
    pub fn update(path: &Path, change: impl FnOnce(&mut State)) {
        let mut s = State::read(path);
        change(&mut s);
        let _ = write_atomic(path, s.to_yaml().as_bytes());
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
fn backoff(failures: u32) -> Duration {
    DAY * (1 << failures.saturating_sub(1).min(3))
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
        from_yaml(&Yaml::load_from_str(yaml).unwrap()[0])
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
        let quoted_error = |y: &str| y.lines().filter(|l| !l.contains("error:")).count();
        assert_eq!(s.to_yaml().lines().count(), GO.lines().count());
        assert_eq!(quoted_error(&s.to_yaml()), GO.lines().count() - 1);
        for line in GO.lines().filter(|l| !l.contains("error:")) {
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
