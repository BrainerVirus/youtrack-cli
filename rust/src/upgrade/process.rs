//! Child processes: the new binary, the verifier helper, gh, and the detached background runs.

use std::fs::OpenOptions;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use super::files::private_dir;
use super::interrupt;
use crate::config::os_error;
use crate::fault::quoted;

/// Bounds one run of a new binary (its `version` or `skill sync`).
const RUN_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Ran {
    /// Why the run failed, as Go words it.
    pub error: Option<String>,
    pub output: Vec<u8>,
}

fn read_all(mut from: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let mut all = vec![];
        let _ = from.read_to_end(&mut all);
        let _ = tx.send(all);
    });
    rx
}

fn exit_error(status: ExitStatus) -> Option<String> {
    if status.success() {
        return None;
    }
    if let Some(code) = status.code() {
        return Some(format!("exit status {code}"));
    }
    #[cfg(unix)]
    if let Some(n) = std::os::unix::process::ExitStatusExt::signal(&status) {
        let name = match n {
            2 => "interrupt".into(),
            4 => "illegal instruction".into(),
            6 => "aborted".into(),
            9 => "killed".into(),
            11 => "segmentation fault".into(),
            15 => "terminated".into(),
            n => format!("signal {n}"),
        };
        return Some(format!("signal: {name}"));
    }
    Some(status.to_string())
}

/// Waits for the child, and kills it once `limit` is over.
fn wait(child: &mut Child, limit: Duration) -> Option<String> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return exit_error(status),
            Ok(None) if started.elapsed() < limit => thread::sleep(Duration::from_millis(2)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Some("signal: killed".into());
            }
            Err(e) => return Some(os_error(&e)),
        }
    }
}

/// Runs a command without standard input and collects what it writes to stdout, and to stderr when
/// `both`.
pub fn run(mut cmd: Command, limit: Duration, both: bool) -> Ran {
    let spawned = (|| -> io::Result<_> {
        cmd.stdin(Stdio::null());
        if interrupt::cancelled() {
            return Err(io::Error::other("context canceled"));
        }
        let (out, w) = io::pipe()?;
        if both {
            cmd.stderr(w.try_clone()?);
        } else {
            cmd.stderr(Stdio::null());
        }
        cmd.stdout(w);
        Ok((cmd.spawn()?, out))
    })();
    let program = cmd.get_program().to_string_lossy().into_owned();
    // The command holds the pipe's write end: reading would never end.
    drop(cmd);
    let (mut child, out) = match spawned {
        Ok(s) => s,
        Err(e) => {
            return Ran {
                error: Some(if interrupt::cancelled() {
                    e.to_string()
                } else {
                    format!("fork/exec {program}: {}", os_error(&e))
                }),
                output: vec![],
            };
        }
    };
    let out = read_all(out);
    let error = {
        let _running = interrupt::running(child.id());
        wait(&mut child, limit)
    };
    Ran {
        error,
        // A grandchild may keep the pipe open; do not wait for it.
        output: out
            .recv_timeout(Duration::from_millis(500))
            .unwrap_or_default(),
    }
}

/// Runs a ytrack binary with its own release check and background upgrade turned off.
fn run_ytrack(exe: &Path, args: &[&str]) -> Ran {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .env("YTRACK_NO_UPDATE_NOTIFIER", "1")
        .env("YTRACK_NO_AUTO_UPGRADE", "1");
    run(cmd, RUN_TIMEOUT, true)
}

/// Refuses a new binary unless its `version` exits 0 and names the release.
pub fn smoke_test(candidate: &Path, version: &str) -> Result<(), String> {
    #[cfg(target_vendor = "apple")]
    if !is_program(candidate) {
        return Err(format!(
            "the new binary failed `ytrack version`: fork/exec {}: exec format error",
            candidate.display()
        ));
    }
    let ran = run_ytrack(candidate, &["version"]);
    if let Some(e) = ran.error {
        return Err(format!("the new binary failed `ytrack version`: {e}"));
    }
    let out = String::from_utf8_lossy(&ran.output);
    if !out.contains(version) {
        return Err(format!(
            "the new binary's `ytrack version` does not name {version}: {}",
            quoted(out.trim())
        ));
    }
    Ok(())
}

/// Refreshes the agent skill copies with the binary at `exe` and returns what it printed. A binary
/// without that command is not an error.
pub fn sync_skills(exe: &Path) -> Result<String, String> {
    let ran = run_ytrack(exe, &["skill", "sync"]);
    let out = String::from_utf8_lossy(&ran.output);
    match ran.error {
        None => Ok(out.trim().into()),
        Some(_) if out.contains("unknown command") => Ok(String::new()),
        Some(e) => Err(format!("`ytrack skill sync`: {e}: {}", out.trim())),
    }
}

/// Stops children from inheriting this process's own input and output. The standard library hands
/// every inheritable handle to a child, so whoever reads this command's output would wait for the
/// child too. Only for a child that is not waited for.
#[cfg(windows)]
fn keep_std_handles() {
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: both calls take any value; one that is no handle only makes the second fail.
        unsafe { SetHandleInformation(GetStdHandle(id), HANDLE_FLAG_INHERIT, 0) };
    }
}

/// Whether macOS would run the file as a program. It hands anything else to the shell, which would
/// run its lines as commands; Linux and Windows refuse it. A file that cannot be read counts as one:
/// running it says what is wrong.
#[cfg(target_vendor = "apple")]
fn is_program(path: &Path) -> bool {
    let mut start = vec![];
    let read = std::fs::File::open(path).and_then(|f| f.take(4).read_to_end(&mut start));
    // Mach-O, 64-bit or universal, and scripts that name their interpreter.
    read.is_err()
        || start.starts_with(b"#!")
        || matches!(
            start[..],
            [0xCF, 0xFA, 0xED, 0xFE] | [0xCA, 0xFE, 0xBA, 0xBE | 0xBF]
        )
}

/// Starts `exe` away from this process's terminal and process group, with its output in `log`, and
/// does not wait for it: no pipe of the caller stays open for the child.
pub fn start_detached(exe: &Path, args: &[&str], log: &Path) -> io::Result<()> {
    if let Some(dir) = log.parent() {
        private_dir(dir, true)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let log = options.open(log)?;
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(unix)]
    {
        // The standard library has process_group, but no call for a new session.
        unsafe extern "C" {
            fn setsid() -> i32;
        }
        // SAFETY: setsid is async-signal-safe, as a call between fork and exec must be.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
                setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        std::os::windows::process::CommandExt::creation_flags(
            &mut cmd,
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
        );
        keep_std_handles();
    }
    cmd.spawn().map(drop)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::upgrade::files::{Temp, temp_dir_in};

    fn script(body: &str) -> (Temp, std::path::PathBuf) {
        let dir = temp_dir_in(&std::env::temp_dir(), "ytrack-test-").unwrap();
        let path = dir.0.join("ytrack");
        // Written by another process: a test that forks while this one had the file open for writing
        // would make running it fail with "text file busy".
        let mut write = Command::new("/bin/sh");
        write.args([
            "-c",
            r#"printf '#!/bin/sh\n%s\n' "$1" > "$0" && chmod 755 "$0""#,
        ]);
        assert!(write.arg(&path).arg(body).status().unwrap().success());
        (dir, path)
    }

    fn sh(body: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", body]);
        cmd
    }

    #[test]
    fn given_a_new_binary_only_one_that_names_the_release_passes() {
        let missing = smoke_test(Path::new("/no/such/ytrack"), "0.11.0");
        assert_eq!(
            missing.unwrap_err(),
            "the new binary failed `ytrack version`: fork/exec /no/such/ytrack: no such file or directory"
        );
        let check = |body| {
            let (_dir, path) = script(body);
            smoke_test(&path, "0.11.0")
        };
        assert_eq!(check("echo ytrack version 0.11.0"), Ok(()));
        assert_eq!(
            check("echo ytrack version 0.11.0; exit 3").unwrap_err(),
            "the new binary failed `ytrack version`: exit status 3"
        );
        assert_eq!(
            check("echo ytrack version 0.1.0").unwrap_err(),
            "the new binary's `ytrack version` does not name 0.11.0: \"ytrack version 0.1.0\""
        );
        assert_eq!(
            check("kill -SEGV $$").unwrap_err(),
            "the new binary failed `ytrack version`: signal: segmentation fault"
        );
    }

    #[test]
    fn given_a_skill_sync_it_returns_the_output_or_why_it_failed() {
        let sync = |body| {
            let (_dir, path) = script(body);
            sync_skills(&path)
        };
        assert_eq!(sync("echo done: $1 $2"), Ok("done: skill sync".into()));
        assert_eq!(
            sync("echo 'ytrack: unknown command' >&2; exit 1"),
            Ok(String::new())
        );
        assert_eq!(
            sync("echo broken >&2; exit 1"),
            Err("`ytrack skill sync`: exit status 1: broken".into())
        );
    }

    #[test]
    fn given_a_child_that_hangs_it_is_killed() {
        let started = Instant::now();
        let ran = run(sh("echo a; sleep 30"), Duration::from_millis(100), false);
        assert_eq!(ran.error.as_deref(), Some("signal: killed"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn given_two_streams_it_collects_both_only_when_asked() {
        let both = "echo out; echo err >&2";
        assert_eq!(run(sh(both), RUN_TIMEOUT, false).output, b"out\n");
        assert_eq!(run(sh(both), RUN_TIMEOUT, true).output, b"out\nerr\n");
    }
}
