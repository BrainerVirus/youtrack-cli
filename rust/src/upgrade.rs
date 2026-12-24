//! `ytrack upgrade`, the daily release check and the background upgrade.
//!
//! A release is installed only when its checksums file carries a Sigstore signature by this
//! repository's release workflow, the archive has the SHA-256 listed there, and the new binary
//! runs. Any failed check leaves the installed binary as it is.

mod download;
mod files;
mod interrupt;
// main.rs calls `notice::start` and `Notice::finish` around a command; until it does, they are
// unused outside the tests.
#[allow(dead_code)]
pub mod notice;
mod process;
mod release;
mod stamp;
mod state;
#[allow(unexpected_cfgs)]
mod verifier;
mod version;
mod web;

use std::cell::{OnceCell, RefCell};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::App;
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::output::{Style, paint, print};
use download::{Downloader, platform};
use files::NotReplaced;
use release::{GitHub, REPO, Release, ReleaseError, Token};
use stamp::Stamp;
use state::{State, soaked, state_path};
use version::{is_release, manager, newer};
use web::Web;

/// Bounds one request with its body: an archive on a slow line takes a while.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Bounds `ytrack upgrade --refresh`, which nobody waits for.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(30);
const LOCK_FILE: &str = "upgrade.lock";

/// Writes a line to stderr. A background run must not end because nobody reads it.
fn note(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// The flags that exclude each other, in the order cobra checks them.
const EXCLUSIVE: [&[&str]; 3] = [
    &["auto", "check"],
    &["auto", "version"],
    &["refresh", "auto", "check", "version"],
];

pub fn run(app: &App, p: &Parsed) -> Result<()> {
    if let Some(arg) = p.args.first() {
        return usage(format!(
            "unexpected argument {} for \"ytrack upgrade\"",
            quoted(arg)
        ));
    }
    for group in EXCLUSIVE {
        let mut set: Vec<&str> = group.iter().copied().filter(|f| p.changed(f)).collect();
        set.sort_unstable();
        if set.len() > 1 {
            return Err(Fault::Other(format!(
                "if any flags in the group [{}] are set none of the others can be; [{}] were all set",
                group.join(" "),
                set.join(" ")
            )));
        }
    }
    let current = app.version.strip_prefix('v').unwrap_or(app.version);
    if p.on("auto") {
        return run_auto(current);
    }
    if p.on("refresh") {
        return run_refresh(current);
    }
    run_upgrade(app, current, p.on("check"), p.text("version"))
}

fn github(current: &str, total: Option<Duration>) -> GitHub {
    GitHub {
        web: Web::new(current, REQUEST_TIMEOUT, total),
        token: Token::EnvOrGh(OnceCell::new()),
    }
}

fn located() -> Result<(PathBuf, PathBuf)> {
    files::executable().map_err(|e| {
        Fault::Other(format!(
            "cannot locate the ytrack binary: {}",
            files::go_io(&e)
        ))
    })
}

fn managed(exe: &Path, resolved: &Path) -> Option<version::Manager> {
    manager([&exe.to_string_lossy(), &resolved.to_string_lossy()])
}

fn other(e: ReleaseError) -> Fault {
    Fault::Other(e.message())
}

/// Asks for the latest release and caches it, whatever the last check's age: the command that
/// started this run recorded the attempt.
fn run_refresh(current: &str) -> Result<()> {
    let path = state_path()?;
    let now = Stamp::now();
    let latest = github(current, Some(REFRESH_TIMEOUT)).latest();
    record_check(&path, &latest, now);
    latest.map(drop).map_err(other)
}

/// Records a check, also a failed one, so an offline machine asks once a day and keeps the release
/// it knew.
fn record_check(path: &Path, latest: &std::result::Result<Release, ReleaseError>, now: Stamp) {
    State::update(path, |s| {
        s.checked_at = now;
        if let Ok(rel) = latest
            && rel.stable()
        {
            s.set_latest(rel);
        }
    });
}

fn run_upgrade(app: &App, current: &str, check: bool, version: &str) -> Result<()> {
    let (exe, resolved) = located()?;
    if let Some(m) = managed(&exe, &resolved) {
        note(&format!(
            "ytrack was installed with {}; upgrade it with:",
            m.name
        ));
        return print(format!("{}\n", m.command).as_bytes());
    }
    // A development build is replaced only by a release the user names.
    if version.is_empty() && !check && !is_release(current) {
        return Err(Fault::Other(format!(
            "ytrack {current} is a development build; not replacing it with the latest release. \
             Rebuild it from your checkout, or install a release over it with `ytrack upgrade \
             --version vX.Y.Z`"
        )));
    }
    files::remove_old(&resolved);

    let github = github(current, None);
    let rel = if version.is_empty() {
        github.latest().map_err(other)?
    } else {
        github.tag(version).map_err(|e| match e {
            ReleaseError::NotFound => Fault::Other(format!("release {version} not found")),
            e => other(e),
        })?
    };
    let latest = rel.version();
    let up_to_date = format!("ytrack {current} is up to date\n");
    if check {
        let answer = if !is_release(current) {
            format!("the latest release is {latest} (installed: {current}, a development build)\n")
        } else if newer(latest, current) {
            format!(
                "ytrack {latest} is available (installed: {current})\n{}\nRun `ytrack upgrade` to \
                 install it.\n",
                rel.url
            )
        } else {
            up_to_date
        };
        return print(answer.as_bytes());
    }
    if version.is_empty() && !newer(latest, current) {
        return print(up_to_date.as_bytes());
    }
    if version.strip_prefix('v').unwrap_or(version) == current {
        return print(format!("ytrack {current} is already installed\n").as_bytes());
    }
    if verifier::built_in().is_none() {
        note(
            "this ytrack was built from source and cannot verify release signatures; upgrade it with:",
        );
        let tag = if version.is_empty() {
            "latest"
        } else {
            version
        };
        return print(format!("go install github.com/{REPO}/cmd/ytrack@{tag}\n").as_bytes());
    }
    // Without a state directory there is no lock and nothing to record.
    let state = state_path().ok();
    let _lock = match &state {
        Some(path) => Some(
            files::lock(&path.with_file_name(LOCK_FILE))
                .map_err(|e| Fault::Other(format!("{e}; try again in a minute")))?,
        ),
        None => None,
    };
    let (os, arch) = platform();
    note(&format!("Downloading ytrack {latest} for {os}/{arch}..."));
    install(&github, &rel, &resolved).map_err(Fault::Other)?;
    if let Some(path) = &state {
        State::update(path, |s| {
            s.auto.record_success(current, latest, Stamp::now(), false);
        });
    }
    note(&format!(
        "{} Upgraded ytrack {current} to {latest} ({})",
        paint(app.io.err_color, Style::Green, "✓"),
        resolved.display()
    ));
    match process::sync_skills(&resolved) {
        Ok(said) if said.is_empty() => {}
        Ok(said) => note(&said),
        Err(e) => note(&format!("! the agent skills were not refreshed: {e}")),
    }
    Ok(())
}

/// Downloads and verifies a release, runs the new binary's `version` and swaps it in. Any failure
/// leaves the installed binary untouched.
fn install(github: &GitHub, rel: &Release, resolved: &Path) -> std::result::Result<(), String> {
    let unchanged = |why: String| format!("{why}; {} was not changed", resolved.display());
    let downloader = Downloader {
        github,
        verifier: verifier::built_in(),
        notice: note,
        listed: RefCell::new(None),
    };
    let binary = downloader
        .binary(rel)
        .map_err(|e| if e.refused { unchanged(e.msg) } else { e.msg })?;
    let smoke = |candidate: &Path| process::smoke_test(candidate, rel.version());
    files::replace_executable(resolved, &binary, smoke).map_err(|e| match e {
        NotReplaced::Refused(why) => unchanged(format!("refusing to upgrade: {why}")),
        NotReplaced::Failed(why) => format!("replacing {}: {why}", resolved.display()),
    })
}

/// The background upgrade: installs the latest release once it is a day old, and records the
/// outcome for the next interactive run to report.
fn run_auto(current: &str) -> Result<()> {
    const NOT_NOW: &str = "not upgrading in the background";
    let path = state_path()?;
    let (exe, resolved) = located()?;
    let skipped = |why: String| {
        note(&why);
        Ok(())
    };
    if let Some(m) = managed(&exe, &resolved) {
        return skipped(format!("ytrack was installed with {}; {NOT_NOW}", m.name));
    }
    if !is_release(current) {
        return skipped(format!(
            "ytrack {current} is a development build; {NOT_NOW}"
        ));
    }
    if verifier::built_in().is_none() {
        return skipped(format!(
            "this ytrack was built from source and cannot verify release signatures; {NOT_NOW}"
        ));
    }
    let _lock = match files::lock(&path.with_file_name(LOCK_FILE)) {
        Ok(lock) => lock,
        Err(e) => return skipped(format!("{e}; {NOT_NOW}")),
    };
    let now = Stamp::now();
    let state = State::read(&path);
    if state.auto.backing_off(&now) {
        return skipped(format!(
            "the last background upgrade failed; next attempt after {}",
            state.auto.retry_at.rfc3339()
        ));
    }
    files::remove_old(&resolved);

    let github = github(current, None);
    let rel = match github.latest() {
        Ok(rel) => rel,
        Err(e) => {
            let e = e.message();
            State::update(&path, |s| {
                let known = s.latest_version.clone();
                s.auto.record_failure(&known, &e, now);
            });
            return Err(Fault::Other(e));
        }
    };
    let mut published = rel.published_at;
    State::update(&path, |s| {
        s.checked_at = now;
        if rel.stable() {
            // Keeps the time cached for a release that the releases page named.
            s.set_latest(&rel);
            published = s.latest_published_at;
        }
    });
    let latest = rel.version();
    if !rel.stable() || !newer(latest, current) {
        return skipped(format!("ytrack {current} is up to date"));
    }
    if published.is_zero() {
        return skipped(format!(
            "ytrack {latest} is out, but its publication time is unknown (GitHub's API is \
             rate-limited); waiting for a later check before installing it"
        ));
    }
    if !soaked(&published, &now) {
        return skipped(format!(
            "ytrack {latest} was published at {}; waiting 24h0m0s before installing it",
            published.rfc3339()
        ));
    }
    note(&format!(
        "{} upgrading ytrack {current} to {latest} ({})",
        now.rfc3339(),
        resolved.display()
    ));
    if let Err(e) = install(&github, &rel, &resolved) {
        State::update(&path, |s| s.auto.record_failure(latest, &e, now));
        return Err(Fault::Other(e));
    }
    State::update(&path, |s| {
        s.auto.record_success(current, latest, now, true);
    });
    note(&format!("upgraded ytrack {current} to {latest}"));
    match process::sync_skills(&resolved) {
        Ok(said) if said.is_empty() => {}
        Ok(said) => note(&said),
        Err(e) => note(&format!("the agent skills were not refreshed: {e}")),
    }
    Ok(())
}
