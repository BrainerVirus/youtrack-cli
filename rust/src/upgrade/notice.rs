//! Keeps ytrack current around a command: the daily release check, its notice, and the start of
//! the background upgrade.
//!
//! The check runs beside the command and is recorded when the command is over. One still in flight
//! then is handed to a detached `ytrack upgrade --refresh`, so a slow network never holds the exit.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

use saphyr::{LoadableYamlNode, Yaml};

use super::release::{GitHub, Release, ReleaseError, Token};
use super::stamp::Stamp;
use super::state::{Cached, State, boolean, state_path};
use super::version::is_release;
use super::web::Web;
use super::{LOCK_FILE, files, managed, process};
use crate::config::{App, Config, env};
use crate::output::sanitize;

/// Bounds the release check that runs beside a command.
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a finished command waits for a check still in flight.
const GRACE: Duration = Duration::from_millis(5);

/// What the last background upgrade printed, next to state.yml.
pub const AUTO_LOG: &str = "auto-upgrade.log";

type Checked = Result<Release, ReleaseError>;

/// What `start` found, for `finish` to act on.
#[derive(Default)]
pub struct Notice {
    current: String,
    /// The state file as it was before the command; None when the release check is off.
    state: Option<Cached>,
    /// The output is JSON: print no notices.
    quiet: bool,
    /// YTRACK_NO_AUTO_UPGRADE does not forbid a background upgrade.
    auto: bool,
    /// Read already, for the check.
    preferences: Option<(bool, bool)>,
    check: Option<Receiver<Checked>>,
}

pub fn on(name: &str) -> bool {
    turned_on(&env(name))
}

fn turned_on(value: &str) -> bool {
    !matches!(value, "" | "0" | "false")
}

pub fn in_ci() -> bool {
    ["CI", "BUILD_NUMBER", "RUN_ID"]
        .iter()
        .any(|v| !env(v).is_empty())
}

/// Whether the release check runs for the command at `path`, e.g. "issue list".
fn checked(path: &str) -> bool {
    const NEVER: [&str; 8] = [
        "",
        "upgrade",
        "skill",
        "completion",
        "doctor",
        "feedback",
        "__complete",
        "__completeNoDesc",
    ];
    !NEVER.contains(&path.split(' ').next().unwrap_or_default())
}

/// `check_update` and `auto_upgrade` in config.yml; None when the configuration does not load.
fn preferences() -> Option<(bool, bool)> {
    let dir = Config::load().ok()?.dir;
    read_preferences(&std::fs::read_to_string(dir.join("config.yml")).unwrap_or_default())
}

fn read_preferences(yaml: &str) -> Option<(bool, bool)> {
    let docs = Yaml::load_from_str(yaml).ok()?;
    let read = |key| match docs.first().and_then(|y| y.as_mapping_get(key)) {
        None => Some(true),
        Some(v) if v.is_null() => Some(true),
        Some(v) => v.as_bool().or_else(|| boolean(v.as_str()?)),
    };
    let (check, auto) = (read("check_update")?, read("auto_upgrade")?);
    Some((check, check && auto))
}

/// Call once the command, its flags and its arguments are accepted and before it runs. `json` is
/// whether --json was given.
///
/// Every command pays for this, so it reads only the state file. The configuration is read when
/// there is something to do that it can forbid, which is about once a day.
pub fn start(app: &App, path: &str, json: bool) -> Notice {
    let current = app.version.strip_prefix('v').unwrap_or(app.version);
    if !checked(path) || !is_release(current) || on("YTRACK_NO_UPDATE_NOTIFIER") || in_ci() {
        return Notice::default();
    }
    let Ok(file) = state_path() else {
        return Notice::default();
    };
    let state = Cached::read(file);
    let due = state.known.check_due(&Stamp::now());
    let preferences = if due { preferences() } else { None };
    if due && !preferences.is_some_and(|(check, _)| check) {
        return Notice::default();
    }
    Notice {
        current: current.into(),
        state: Some(state),
        quiet: json,
        auto: !on("YTRACK_NO_AUTO_UPGRADE"),
        preferences,
        check: due.then(|| check(current.into())),
    }
}

/// Asks for the latest release on a thread that writes nothing: the process may end at any time.
fn check(current: String) -> Receiver<Checked> {
    let (tx, rx) = channel();
    // Without a thread the receiver reads as a failed check.
    let _ = thread::Builder::new().spawn(move || {
        let github = GitHub {
            web: Box::new(Web::new(&current, CHECK_TIMEOUT, Some(CHECK_TIMEOUT))),
            token: Token::Env,
        };
        let _ = tx.send(github.latest());
    });
    rx
}

/// What `finish` needs besides the state file, each asked for only when it matters.
struct Outside<'a> {
    err: &'a mut dyn Write,
    terminal: &'a dyn Fn() -> bool,
    preferences: &'a dyn Fn() -> Option<(bool, bool)>,
    /// Starts `exe` detached, with arguments and a log file.
    spawn: &'a mut dyn FnMut(&Path, &[&str], &Path),
    exe: &'a dyn Fn() -> Option<(PathBuf, PathBuf)>,
}

impl Notice {
    /// Call when the command is over and its error is printed.
    pub fn finish(self) {
        if self.state.is_none() {
            return;
        }
        self.finish_with(
            Stamp::now(),
            GRACE,
            &mut Outside {
                err: &mut std::io::stderr(),
                terminal: &|| std::io::stderr().is_terminal(),
                preferences: &preferences,
                spawn: &mut |exe, args, log| {
                    let _ = process::start_detached(exe, args, log);
                },
                exe: &|| files::executable().ok(),
            },
        );
    }

    fn finish_with(self, now: Stamp, grace: Duration, out: &mut Outside) {
        let Some(mut state) = self.state else {
            return;
        };
        if self.quiet && !self.auto && self.check.is_none() {
            return;
        }
        // Another ytrack may have told the user, or upgraded, while the command ran.
        state.follow();
        let current = self.current.as_str();
        let telling =
            |s: &State| !self.quiet && (s.notice_due(current, &now) || s.upgrade_to_announce());
        let upgrading = |s: &State| self.auto && s.auto_due(current, &now);
        if self.check.is_none() && !telling(&state.known) && !upgrading(&state.known) {
            return;
        }
        let Some((true, auto)) = self.preferences.or_else(out.preferences) else {
            return;
        };
        let notify = !self.quiet && (out.terminal)();
        // A release already cached prints at once; one that this check finds, after it.
        let printed = notify && print_pending(current, &mut state, now, out);
        if let Some(check) = &self.check {
            match check.recv_timeout(grace) {
                Ok(latest) => state.update(|s| s.record_check(&latest, now)),
                Err(RecvTimeoutError::Timeout) => hand_off(&mut state, now, out),
                Err(RecvTimeoutError::Disconnected) => state.update(|s| s.checked_at = now.local()),
            }
        }
        if notify {
            if !printed {
                print_pending(current, &mut state, now, out);
            }
            print_upgraded(&mut state, out);
        }
        if auto && upgrading(&state.known) {
            start_auto_upgrade(&mut state, now, out);
        }
    }
}

/// Prints the cached newer release if a notice is due, with the last background failure.
fn print_pending(current: &str, state: &mut Cached, now: Stamp, out: &mut Outside) -> bool {
    let s = &state.known;
    if !s.notice_due(current, &now) {
        return false;
    }
    let manager = (out.exe)().and_then(|(exe, to)| managed(&exe, &to));
    let _ = writeln!(
        out.err,
        "A new release of ytrack is available: {current} → {}; run `{}` ({})",
        s.latest_version,
        manager.map_or("ytrack upgrade", |m| m.command),
        s.latest_url
    );
    if !s.auto.error.is_empty() {
        let _ = writeln!(
            out.err,
            "The background upgrade to {} failed at {}: {}; it retries after {}",
            s.auto.failed_version,
            s.auto.failed_at.local().date_time(),
            sanitize(&s.auto.error, false),
            s.auto.retry_at.local().date_time()
        );
    }
    state.update(|s| {
        s.notified_at = now.local();
        s.notified_version.clone_from(&s.latest_version);
    });
    true
}

fn start_auto_upgrade(state: &mut Cached, now: Stamp, out: &mut Outside) {
    let Some((exe, resolved)) = (out.exe)() else {
        return;
    };
    let writable = resolved.parent().is_some_and(files::dir_writable);
    if managed(&exe, &resolved).is_some()
        || !writable
        || files::lock_held(&state.path.with_file_name(LOCK_FILE))
    {
        return;
    }
    state.update(|s| s.auto.started_at = now.local());
    let log = state.path.with_file_name(AUTO_LOG);
    (out.spawn)(&resolved, &["upgrade", "--auto"], &log);
}

/// Records the unfinished check as the day's attempt and lets a detached process finish it. When
/// that cannot start, the next check is a day away all the same.
fn hand_off(state: &mut Cached, now: Stamp, out: &mut Outside) {
    state.update(|s| s.checked_at = now.local());
    if let Some((_, resolved)) = (out.exe)() {
        let log = state.path.with_file_name("release-check.log");
        (out.spawn)(&resolved, &["upgrade", "--refresh"], &log);
    }
}

/// Announces, once, a background upgrade that worked.
fn print_upgraded(state: &mut Cached, out: &mut Outside) {
    if !state.known.upgrade_to_announce() {
        return;
    }
    let auto = &state.known.auto;
    let _ = writeln!(
        out.err,
        "ytrack upgraded {} → {} in the background",
        auto.from, auto.to
    );
    state.update(|s| s.auto.announced = true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upgrade::files::{Temp, temp_dir_in};
    use crate::upgrade::state::Auto;

    struct World {
        dir: Temp,
        exe: PathBuf,
        preferences: Option<(bool, bool)>,
        terminal: bool,
        spawned: Vec<String>,
    }

    fn at(s: &str) -> Stamp {
        Stamp::parse(s).unwrap()
    }

    /// 0.11.0 is cached, a day old, and the last check is recent.
    fn cached() -> State {
        State {
            checked_at: at("2026-12-24T09:00:00Z"),
            latest_version: "0.11.0".into(),
            latest_url: "https://example.com/v0.11.0".into(),
            latest_published_at: at("2026-12-23T10:00:00Z"),
            ..State::default()
        }
    }

    impl World {
        fn new(state: &State) -> World {
            let dir = temp_dir_in(&std::env::temp_dir(), "ytrack-test-").unwrap();
            let w = World {
                exe: dir.0.join("bin/ytrack"),
                dir,
                preferences: Some((true, true)),
                terminal: true,
                spawned: vec![],
            };
            files::private_dir(&w.dir.0.join("bin"), true).unwrap();
            State::update(&w.path(), |s| *s = state.clone());
            w
        }

        fn path(&self) -> PathBuf {
            self.dir.0.join("state/state.yml")
        }

        fn notice(&self) -> Notice {
            Notice {
                current: "0.10.1".into(),
                state: Some(Cached::read(self.path())),
                quiet: false,
                auto: false,
                preferences: None,
                check: None,
            }
        }

        /// Finishes at 2026-12-24 10:00 UTC and returns what stderr got.
        fn finish(&mut self, n: Notice) -> String {
            let mut err = vec![];
            let mut spawned = vec![];
            n.finish_with(
                at("2026-12-24T10:00:00Z"),
                Duration::from_millis(20),
                &mut Outside {
                    err: &mut err,
                    terminal: &|| self.terminal,
                    preferences: &|| self.preferences,
                    spawn: &mut |exe, args, log| {
                        let log = log.file_name().unwrap().to_string_lossy();
                        spawned.push(format!("{} {} > {log}", exe.display(), args.join(" ")));
                    },
                    exe: &|| Some((self.exe.clone(), self.exe.clone())),
                },
            );
            self.spawned.extend(spawned);
            String::from_utf8(err).unwrap()
        }
    }

    const NOTICE: &str = "A new release of ytrack is available: 0.10.1 → 0.11.0; run `ytrack \
                          upgrade` (https://example.com/v0.11.0)\n";

    #[test]
    fn given_a_variable_set_to_no_it_is_off() {
        for (value, on) in [
            ("", false),
            ("0", false),
            ("false", false),
            ("1", true),
            ("no", true),
        ] {
            assert_eq!(turned_on(value), on, "{value:?}");
        }
    }

    #[test]
    fn given_a_cached_newer_release_it_is_announced_once() {
        let mut w = World::new(&cached());
        assert_eq!(w.finish(w.notice()), NOTICE);
        assert_eq!(w.finish(w.notice()), "");
        assert!(w.spawned.is_empty());
    }

    #[test]
    fn given_json_output_no_terminal_or_check_update_off_nothing_is_announced() {
        let mut s = cached();
        s.auto.to = "0.10.1".into();
        let mut w = World::new(&s);
        let quiet = Notice {
            quiet: true,
            ..w.notice()
        };
        assert_eq!(w.finish(quiet), "");
        w.terminal = false;
        assert_eq!(w.finish(w.notice()), "");
        w.terminal = true;
        for off in [None, Some((false, false))] {
            w.preferences = off;
            assert_eq!(w.finish(w.notice()), "");
        }
        assert_eq!(State::read(&w.path()), s, "nothing is marked as told");
        w.preferences = Some((true, false));
        assert_eq!(w.finish(w.notice()).lines().count(), 2);
    }

    #[test]
    fn given_another_ytrack_that_told_the_user_meanwhile_it_says_nothing() {
        let mut w = World::new(&cached());
        let (first, second) = (w.notice(), w.notice());
        assert_eq!(w.finish(first), NOTICE);
        assert_eq!(w.finish(second), "");
    }

    #[test]
    fn given_nothing_to_do_it_does_not_ask_for_the_configuration() {
        let mut s = cached();
        s.latest_version = "0.10.1".into();
        let w = World::new(&s);
        let n = Notice {
            auto: true,
            ..w.notice()
        };
        let never = || panic!("asked");
        n.finish_with(
            at("2026-12-24T10:00:00Z"),
            GRACE,
            &mut Outside {
                err: &mut vec![],
                terminal: &|| panic!("asked"),
                preferences: &|| panic!("asked"),
                spawn: &mut |_, _, _| never(),
                exe: &|| panic!("asked"),
            },
        );
    }

    #[test]
    fn given_a_managed_binary_the_notice_names_its_command_and_no_upgrade_starts() {
        let mut w = World::new(&cached());
        w.exe = w.dir.0.join("Caskroom/ytrack/0.10.1/ytrack");
        files::private_dir(w.exe.parent().unwrap(), true).unwrap();
        let n = Notice {
            auto: true,
            ..w.notice()
        };
        let said = w.finish(n);
        assert!(said.contains("run `brew upgrade brainervirus/tap/ytrack`"));
        assert!(w.spawned.is_empty());
    }

    #[test]
    fn given_a_failed_background_upgrade_the_notice_says_why_without_control_characters() {
        let mut s = cached();
        let failed_at = at("2026-12-24T08:00:00Z");
        s.auto
            .record_failure("0.11.0", "HTTP \u{1b}[31m502", failed_at);
        let mut w = World::new(&s);
        let said = w.finish(w.notice());
        let (failed, retry) = (failed_at.local(), at("2026-12-25T08:00:00Z").local());
        let want = format!(
            "The background upgrade to 0.11.0 failed at {}: HTTP [31m502; it retries after {}\n",
            failed.date_time(),
            retry.date_time()
        );
        assert_eq!(said.strip_prefix(NOTICE), Some(&*want));
    }

    #[test]
    fn given_a_finished_background_upgrade_it_is_announced_once() {
        let mut w = World::new(&State {
            auto: Auto {
                from: "0.10.0".into(),
                to: "0.10.1".into(),
                ..Auto::default()
            },
            ..State::default()
        });
        let want = "ytrack upgraded 0.10.0 → 0.10.1 in the background\n";
        assert_eq!(w.finish(w.notice()), want);
        assert_eq!(w.finish(w.notice()), "");
    }

    #[test]
    fn given_a_check_that_finished_it_is_cached_and_announced() {
        let mut w = World::new(&State::default());
        let (tx, rx) = channel();
        let mut rel = Release::named("v0.11.0");
        rel.published_at = at("2026-12-24T09:59:00Z");
        assert!(tx.send(Ok(rel)).is_ok());
        let n = Notice {
            auto: true,
            check: Some(rx),
            ..w.notice()
        };
        assert!(w.finish(n).contains("0.10.1 → 0.11.0"));
        let s = State::read(&w.path());
        assert_eq!(s.checked_at, at("2026-12-24T10:00:00Z").local());
        assert_eq!(s.latest_published_at, at("2026-12-24T09:59:00Z"));
        assert!(w.spawned.is_empty(), "the release is a minute old");
    }

    #[test]
    fn given_a_check_that_failed_the_known_release_stays() {
        let mut w = World::new(&cached());
        let (tx, rx) = channel();
        assert!(tx.send(Err(ReleaseError::NotFound)).is_ok());
        let n = Notice {
            check: Some(rx),
            ..w.notice()
        };
        w.finish(n);
        let s = State::read(&w.path());
        assert_eq!(s.checked_at, at("2026-12-24T10:00:00Z").local());
        assert_eq!(s.latest_version, "0.11.0");
    }

    #[test]
    fn given_a_check_still_in_flight_a_detached_refresh_takes_over() {
        let mut w = World::new(&State::default());
        let (_tx, rx) = channel();
        let n = Notice {
            check: Some(rx),
            ..w.notice()
        };
        assert_eq!(w.finish(n), "");
        let want = format!("{} upgrade --refresh > release-check.log", w.exe.display());
        assert_eq!(w.spawned, [want]);
        let now = at("2026-12-24T10:00:01Z");
        assert!(!State::read(&w.path()).check_due(&now));
    }

    #[test]
    fn given_a_soaked_release_one_background_upgrade_starts_unless_something_forbids_it() {
        let auto = |w: &World| Notice {
            auto: true,
            quiet: true,
            ..w.notice()
        };
        let mut w = World::new(&cached());
        assert_eq!(w.finish(auto(&w)), "");
        w.finish(auto(&w));
        let want = format!("{} upgrade --auto > auto-upgrade.log", w.exe.display());
        assert_eq!(w.spawned, [want], "once per hour");

        let mut w = World::new(&cached());
        w.finish(Notice {
            quiet: true,
            ..w.notice()
        });
        for forbidden in [None, Some((false, false)), Some((true, false))] {
            w.preferences = forbidden;
            w.finish(auto(&w));
        }
        w.preferences = Some((true, true));
        let lock = files::lock(&w.path().with_file_name(LOCK_FILE));
        w.finish(auto(&w));
        assert!(w.spawned.is_empty());
        drop(lock);
        w.finish(auto(&w));
        assert_eq!(w.spawned.len(), 1);
    }

    #[test]
    fn given_a_command_that_works_offline_there_is_no_check() {
        for path in ["issue list", "version", "auth status", "help"] {
            assert!(checked(path), "{path}");
        }
        for path in ["", "upgrade", "skill sync", "doctor", "__complete"] {
            assert!(!checked(path), "{path}");
        }
    }

    #[test]
    fn given_config_yml_check_update_turns_both_off() {
        assert_eq!(read_preferences(""), Some((true, true)));
        assert_eq!(read_preferences("auto_upgrade: false"), Some((true, false)));
        assert_eq!(read_preferences("check_update: no"), Some((false, false)));
        assert_eq!(read_preferences("check_update: 3"), None);
    }
}
