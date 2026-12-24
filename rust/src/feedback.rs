//! `ytrack feedback`: a bug, question or idea as a GitHub issue, scrubbed of private data, shown in
//! full and sent only after confirmation.

mod command;
mod scrub;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::auth::{answered, browse};
use crate::config::{App, Config, cached_projects, env, home, os_error, work_dirs};
use crate::doctor;
use crate::editor::temp_file;
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::escape;
use crate::output::print;
use crate::prompt;
use scrub::{Scrubber, project_dirs};

const REPO: &str = "BrainerVirus/youtrack-cli";
const ADVISORY: &str = "https://github.com/BrainerVirus/youtrack-cli/security/advisories/new";
/// GitHub and browsers refuse much longer links.
const MAX_URL: usize = 8000;

struct Kind {
    prefix: &'static str,
    label: &'static str,
    happened: &'static str,
    expected: &'static str,
}

fn kind_of(name: &str) -> Option<Kind> {
    let (prefix, label, happened, expected) = match name {
        "bug" => ("bug: ", "bug", "What happened", "What I expected"),
        "idea" => ("feat: ", "enhancement", "Idea", "Why"),
        "question" => ("question: ", "", "Question", "Context"),
        _ => return None,
    };
    Some(Kind {
        prefix,
        label,
        happened,
        expected,
    })
}

/// What the user wrote.
struct Report {
    title: String,
    actual: String,
    expected: String,
    command: String,
}

/// Runs the command at `path`.
pub fn run(app: &App, _path: &str, p: &Parsed) -> Result<()> {
    p.no_args()?;
    if p.text("kind") == "security" {
        eprintln!("Report security problems privately: {ADVISORY} (see SECURITY.md).");
        return Err(Fault::Other(format!(
            "ytrack feedback does not send security reports; use {ADVISORY}"
        )));
    }
    let Some(kind) = kind_of(p.text("kind")) else {
        return usage(format!(
            "invalid --kind {}: use bug, question, idea or security",
            quoted(p.text("kind"))
        ));
    };
    let written = ask(app, p)?;
    let checks = doctor::report(app);
    let body = compose(app, &kind, &written, &checks.json);
    let scrubber = scrubber(checks.people);
    let mut title = scrubber.scrub(written.title.trim());
    if !title.to_lowercase().starts_with(kind.prefix) {
        title.insert_str(0, kind.prefix);
    }
    let body = scrubber.scrub(&body);

    let label = match kind.label {
        "" => String::new(),
        label => format!("Labels: {label}\n"),
    };
    print(format!("Repository: {REPO}\nTitle: {title}\n{label}\n{body}").as_bytes())?;
    eprintln!(
        "\nRead the issue above: scrubbing cannot recognize people or saved searches it does not know."
    );
    if p.on("dry-run") {
        return Ok(());
    }
    if !p.on("yes") {
        if !app.io.can_prompt() {
            return usage(
                "sending needs confirmation; pass --yes to send the issue above, or --dry-run",
            );
        }
        let question = format!("Send this issue to github.com/{REPO}?");
        if !answered(prompt::terminal().confirm(&question))? {
            return Err(Fault::Cancelled);
        }
    }
    send(&title, &body, kind.label)
}

/// Asks on a terminal for what the flags left out; elsewhere only --title is needed.
fn ask(app: &App, p: &Parsed) -> Result<Report> {
    let can_ask = app.io.can_prompt();
    if !can_ask && p.text("title").trim().is_empty() {
        return usage("--title required when not running interactively");
    }
    let field = |name: &str, question: &str| match p.text(name) {
        "" if can_ask => answered(prompt::terminal().input(question, "")),
        text => Ok(text.into()),
    };
    let r = Report {
        title: field("title", "Title:")?,
        actual: field("actual", "What happened?")?,
        expected: field("expected", "What did you expect?")?,
        command: field("command", "The failing ytrack command (empty for none):")?,
    };
    if r.title.trim().is_empty() {
        return usage("a title is required");
    }
    Ok(r)
}

/// Whether a version is a release: X.Y.Z, perhaps with a prerelease, but not what `git describe` or
/// Go give a build in between.
fn is_release(version: &str) -> bool {
    let version = version.strip_prefix('v').unwrap_or(version);
    let (core, pre) = match version.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (version, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let number = |s: &str| digits(s) && (s.len() == 1 || !s.starts_with('0'));
    let hex = |s: &str| {
        let lower = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        !s.is_empty() && s.bytes().all(lower)
    };
    let between = |pre: &str| {
        let described = pre.strip_suffix("-dirty").unwrap_or(pre);
        // <commits>-g<commit>, and <time>-<commit> at the end of a Go pseudo-version.
        let words: Vec<&str> = described.rsplitn(3, '-').collect();
        let commits =
            words.len() > 1 && words[0].strip_prefix('g').is_some_and(hex) && digits(words[1]);
        let stamped = pre.rsplit_once('-').is_some_and(|(at, commit)| {
            let time = at.rsplit(['-', '.']).next().unwrap_or_default();
            commit.len() == 12 && hex(commit) && time.len() == 14 && digits(time)
        });
        pre == "dirty" || pre.ends_with("-dirty") || commits || stamped
    };
    core.split('.').count() == 3
        && core.split('.').all(number)
        && !version.contains('+')
        && pre.is_none_or(|pre| !pre.is_empty() && !between(pre))
}

/// The Markdown body, before scrubbing.
fn compose(app: &App, kind: &Kind, r: &Report, checks: &str) -> String {
    let mut out = String::new();
    for (head, text) in [(kind.happened, &r.actual), (kind.expected, &r.expected)] {
        if !text.trim().is_empty() {
            out += &format!("### {head}\n\n{}\n\n", text.trim());
        }
    }
    if !r.command.trim().is_empty() {
        let line = command::scrub(&r.command);
        out += &format!("### Command\n\n```sh\n{line}\n```\n\n");
    }
    let build = if is_release(app.version) {
        "release"
    } else {
        "development build"
    };
    // Go's names, as in the names of the release files.
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        arch => arch,
    };
    out + &format!(
        "### Environment\n\nytrack {} ({build}), {os}/{arch}\n\n\
         <details><summary>ytrack doctor --json</summary>\n\n```json\n{checks}```\n\n</details>\n\n\
         Sent with `ytrack feedback`; hosts, people, projects, issue IDs, paths and tokens are \
         replaced by placeholders.\n",
        app.version
    )
}

/// The output of a small system program, trimmed.
fn said(program: &str, args: &[&str]) -> String {
    let done = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    done.map_or(String::new(), |o| {
        String::from_utf8_lossy(&o.stdout).trim().into()
    })
}

/// The account's name as the system knows it, which $USER may not say.
fn user_name() -> String {
    if cfg!(windows) {
        return env("USERNAME");
    }
    #[cfg(target_os = "linux")]
    if let Ok(me) = std::fs::metadata("/proc/self") {
        let uid = std::os::unix::fs::MetadataExt::uid(&me).to_string();
        let accounts = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
        let named = accounts.lines().find_map(|l| {
            let mut parts = l.split(':');
            let (name, _, id) = (parts.next()?, parts.next()?, parts.next()?);
            (id == uid).then(|| name.to_string())
        });
        if let Some(name) = named {
            return name;
        }
    }
    Some(said("id", &["-un"]))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| env("USER"))
}

fn machine_name() -> String {
    if cfg!(windows) {
        return env("COMPUTERNAME");
    }
    match std::fs::read_to_string("/proc/sys/kernel/hostname") {
        Ok(name) => name.trim().into(),
        Err(_) => said("uname", &["-n"]),
    }
}

/// Knows the private names of this machine and configuration.
fn scrubber(people: Vec<String>) -> Scrubber {
    let mut s = Scrubber {
        home: home().unwrap_or_default(),
        people,
        machine: machine_name(),
        projects: cached_projects(),
        ..Scrubber::default()
    };
    s.people.push(user_name());
    if let Ok(c) = Config::load() {
        for h in &c.hosts {
            s.hosts.extend([h.url.clone(), h.key.clone()]);
            s.people.push(h.user.clone());
        }
    }
    s.hosts.push(env("YTRACK_HOST"));
    s.hosts.retain(|h| !h.is_empty());
    for dir in work_dirs() {
        for name in project_dirs(&s.home, &dir) {
            if !s.dirs.contains(&name) {
                s.dirs.push(name);
            }
        }
    }
    s
}

/// The GitHub CLI on PATH. One found through a relative entry is not run: it would come from the
/// current folder.
fn find_gh() -> Option<PathBuf> {
    let name = if cfg!(windows) { "gh.exe" } else { "gh" };
    let runs = |p: &Path| {
        let Ok(meta) = std::fs::metadata(p) else {
            return false;
        };
        #[cfg(unix)]
        if std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 == 0 {
            return false;
        }
        meta.is_file()
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| runs(p))
        .filter(|p| p.is_absolute())
}

fn logged_in(gh: &Path) -> bool {
    let status = Command::new(gh)
        .args(["auth", "status", "--hostname", "github.com"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    status.is_ok_and(|s| s.success())
}

fn create(gh: &Path, title: &str, body: &str, label: &str) -> Result<()> {
    let failed = |why: String, said: &[u8]| {
        let said = String::from_utf8_lossy(said);
        let msg = format!("gh issue create failed: {why}: {}", said.trim());
        Fault::Other(msg)
    };
    let mut command = Command::new(gh);
    command.args(["issue", "create", "-R", REPO]);
    command.args(["--title", title, "--body-file", "-"]);
    if !label.is_empty() {
        command.args(["--label", label]);
    }
    let started = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = started.map_err(|e| failed(os_error(&e), b""))?;
    if let Some(mut input) = child.stdin.take() {
        // gh may stop before it read everything; its exit code tells.
        let _ = input.write_all(body.as_bytes());
    }
    let done = child
        .wait_with_output()
        .map_err(|e| failed(os_error(&e), b""))?;
    if !done.status.success() {
        let why = match done.status.code() {
            Some(code) => format!("exit status {code}"),
            None => done.status.to_string(),
        };
        return Err(failed(why, &done.stderr));
    }
    eprintln!("Created {}", String::from_utf8_lossy(&done.stdout).trim());
    Ok(())
}

/// Creates the issue with the GitHub CLI when it is logged in, else opens a prefilled page; a body
/// too long for a link goes to a file.
fn send(title: &str, body: &str, label: &str) -> Result<()> {
    if let Some(gh) = find_gh().filter(|gh| logged_in(gh)) {
        return create(&gh, title, body, label);
    }
    let link = |body: Option<&str>| {
        let members = [
            ("body", body),
            ("labels", Some(label)),
            ("title", Some(title)),
        ];
        let query: Vec<String> = members
            .into_iter()
            .filter(|(name, _)| *name != "labels" || !label.is_empty())
            .filter_map(|(name, value)| {
                Some(format!("{name}={}", escape(value?).replace("%20", "+")))
            })
            .collect();
        format!("https://github.com/{REPO}/issues/new?{}", query.join("&"))
    };
    let mut url = link(Some(body));
    if url.len() > MAX_URL {
        let file = temp_file("ytrack-feedback-", ".md", body);
        let file = file.map_err(|e| Fault::Other(os_error(&e)))?;
        url = link(None);
        eprintln!(
            "The issue is too long for a link; paste the body from {}",
            file.display()
        );
    }
    eprintln!("Open {url} to send it.");
    if let Err(why) = browse(&Config::load().unwrap_or_default(), &url) {
        eprintln!("could not open a browser: {why}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_version_it_tells_releases_from_builds_in_between() {
        for v in ["0.10.1", "v1.2.3", "1.0.0-rc.1", "1.0.0-beta-2"] {
            assert!(is_release(v), "{v}");
        }
        for v in [
            "dev",
            "1.2",
            "01.2.3",
            "1.2.3-",
            "1.2.3+dirty",
            "0.8.0-dirty",
            "0.8.0-12-gabc1234",
            "0.8.0-rc.1-12-gabc1234-dirty",
            "0.7.3-0.20261125120000-de37268abcd1",
            "0.0.0-20261125120000-de37268abcd1",
        ] {
            assert!(!is_release(v), "{v}");
        }
    }
}
