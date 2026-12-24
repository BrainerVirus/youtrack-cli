//! Which ytrack runs, its release and its upgrades.
//!
//! The Go build also has texts for a binary that `go install` made, which carries no release
//! verifier. Every Rust build has one, so they have no counterpart here.

use std::path::{Path, PathBuf};

use super::{Check, Status, parent, tilde};
use crate::config::{Config, os_error};
use crate::skill::copy::{clean, follow};
use crate::upgrade::download::platform;
use crate::upgrade::files::{dir_writable, executable, lock_held};
use crate::upgrade::notice::{AUTO_LOG, in_ci, on};
use crate::upgrade::state::State;
use crate::upgrade::version::{Manager, is_release, newer};
use crate::upgrade::{LOCK_FILE, managed};

/// `p` with its symlinks resolved, or as it is when that fails.
fn resolved(p: &Path) -> PathBuf {
    follow(p).unwrap_or_else(|_| clean(p))
}

fn runs(p: &Path) -> bool {
    let Ok(info) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&info.permissions()) & 0o111 == 0 {
        return false;
    }
    !info.is_dir()
}

/// Every ytrack on PATH in its order, once for each file they lead to.
fn on_path() -> Vec<PathBuf> {
    let name = if cfg!(windows) {
        "ytrack.exe"
    } else {
        "ytrack"
    };
    let (mut found, mut seen) = (vec![], vec![]);
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let p = clean(&dir.join(name));
        if dir.as_os_str().is_empty() || !runs(&p) {
            continue;
        }
        let file = resolved(&p);
        if !seen.contains(&file) {
            seen.push(file);
            found.push(p);
        }
    }
    found
}

fn manager_of(exe: &Path) -> Option<Manager> {
    managed(exe, &resolved(exe))
}

/// Which ytrack runs: its version, build and path, who installed it, and other copies on PATH.
pub fn binary(version: &str) -> Check {
    const ID: &str = "ytrack.binary";
    let exe = match executable() {
        Ok((exe, _)) => exe,
        Err(e) => {
            let why = format!("cannot tell where this ytrack is: {}", os_error(&e));
            return Check::warn(ID, why, "run ytrack by its full path");
        }
    };
    let kind = if is_release(version) {
        "release"
    } else {
        "development build"
    };
    let (os, arch) = platform();
    let mut summary = format!("ytrack {version} ({kind}, {os}/{arch}) at {}", tilde(&exe));
    if let Some(m) = manager_of(&exe) {
        summary += &format!(", installed by {}", m.name);
    }
    let copies = on_path();
    let folder = tilde(&parent(&exe));
    let Some((first, others)) = copies.split_first() else {
        summary += "; no ytrack on PATH";
        return Check::warn(ID, summary, format!("add {folder} to PATH"));
    };
    if resolved(first) != resolved(&exe) {
        let first = tilde(first);
        summary += &format!("; `ytrack` on PATH runs {first} instead");
        let fix = format!("remove {first} or put {folder} first on PATH");
        return Check::warn(ID, summary, fix);
    }
    if others.is_empty() {
        return Check::pass(ID, summary);
    }
    let others: Vec<String> = others.iter().map(|p| tilde(p)).collect();
    let others = others.join(", ");
    summary += &format!("; other copies on PATH: {others}");
    let fix = format!("remove the copies you do not use ({others}); the first on PATH wins");
    Check::warn(ID, summary, fix)
}

/// What is turned off, and by what.
enum Off {
    Nothing,
    Upgrades(&'static str),
    Everything(&'static str),
}

fn turned_off(version: &str, config: Option<&Config>) -> Off {
    match () {
        () if !is_release(version) => Off::Everything("a development build"),
        () if in_ci() => Off::Everything("CI"),
        () if on("YTRACK_NO_UPDATE_NOTIFIER") => Off::Everything("YTRACK_NO_UPDATE_NOTIFIER"),
        () if config.is_some_and(|c| !c.check_update()) => {
            Off::Everything("check_update: false in config.yml")
        }
        () if on("YTRACK_NO_AUTO_UPGRADE") => Off::Upgrades("YTRACK_NO_AUTO_UPGRADE"),
        () if config.is_some_and(|c| !c.auto_upgrade()) => {
            Off::Upgrades("auto_upgrade: false in config.yml")
        }
        () => Off::Nothing,
    }
}

/// Compares this ytrack with the release cached in state.yml; it asks nobody.
pub fn version(version: &str, config: Option<&Config>, state: &Path) -> Check {
    const ID: &str = "ytrack.version";
    if !is_release(version) {
        return Check::pass(ID, "development build: not compared with releases");
    }
    let s = State::read(state);
    let latest = &s.latest_version;
    if latest.is_empty() {
        let why = match turned_off(version, config) {
            Off::Everything(why) => format!("no release check (off by {why})"),
            _ => "no release check has run yet; ytrack checks once a day".into(),
        };
        return Check::pass(ID, why);
    }
    if newer(latest, version) {
        let m = executable().ok().and_then(|(exe, _)| manager_of(&exe));
        let summary = format!("ytrack {latest} is available (this is {version})");
        return Check::warn(ID, summary, m.map_or("ytrack upgrade", |m| m.command));
    }
    let checked = s.checked_at.date();
    let summary = format!("{version} is the latest release (checked {checked})");
    Check::pass(ID, summary)
}

/// The release check and the background upgrade: whether they are on, and how the last one went.
pub fn upgrades(version: &str, config: Option<&Config>, state: &Path) -> Check {
    let mut c = Check::pass("ytrack.upgrade", "release notice and background upgrade on");
    match turned_off(version, config) {
        Off::Everything(why) => {
            c.summary = format!("release check, notice and background upgrade off ({why})");
        }
        Off::Upgrades(why) => {
            c.summary = format!("release notice on; background upgrade off ({why})");
        }
        Off::Nothing => {
            if let Ok((exe, _)) = executable() {
                let dir = parent(&resolved(&exe));
                if let Some(m) = manager_of(&exe) {
                    c.summary = format!(
                        "release notice on; background upgrade off (installed by {}; {})",
                        m.name, m.command
                    );
                } else if !dir_writable(&dir) {
                    let dir = tilde(&dir);
                    c.status = Status::Warn;
                    c.summary = format!("background upgrade cannot run: {dir} is not writable");
                    c.fix = format!(
                        "run `ytrack upgrade` as the user who owns {dir}, or reinstall into a \
                         folder you own"
                    );
                }
            }
        }
    }
    // Without a state directory these are bare names, as in the Go build.
    if lock_held(&state.with_file_name(LOCK_FILE)) {
        c.summary += "; an upgrade is running now";
    }
    let a = State::read(state).auto;
    if !a.error.is_empty() {
        let log = tilde(&state.with_file_name(AUTO_LOG));
        c.status = Status::Warn;
        c.summary += &format!(
            "; the background upgrade to {} failed {} time(s), last on {}: {}; next try after {}; \
             log: {log}",
            a.failed_version,
            a.failures,
            a.failed_at.date(),
            a.error,
            a.retry_at.date()
        );
        c.fix = format!("run `ytrack upgrade` to see the error and upgrade now (log: {log})");
    } else if !a.upgraded_at.is_zero() {
        c.summary += &format!(
            "; upgraded {} → {} in the background on {}",
            a.from,
            a.to,
            a.upgraded_at.date()
        );
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_development_build_it_compares_no_release_and_says_why_upgrades_are_off() {
        let nowhere = Path::new("/nonexistent/state.yml");
        let dev = "0.8.0-2-gabc1234-dirty";
        assert!(binary(dev).summary.contains(" (development build, "));
        let c = version(dev, None, nowhere);
        assert_eq!(c.status, Status::Pass);
        assert_eq!(c.summary, "development build: not compared with releases");
        let c = upgrades(dev, None, nowhere);
        assert_eq!((c.status, &*c.fix), (Status::Pass, ""));
        assert_eq!(
            c.summary,
            "release check, notice and background upgrade off (a development build)"
        );
    }
}
