//! `ytrack doctor`: checks of the install, configuration, hosts and agent skill, each with its fix.

mod agent;
mod files;
mod hosts;
mod install;

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use crate::auth::answered;
use crate::config::state_dir;
use crate::config::{App, Config, cache_dir, config_dir, env, home};
use crate::fault::{Fault, Result, usage};
use crate::flags::Parsed;
use crate::output::{Style, json_str, paint, print, sanitize};
use crate::prompt;
use crate::skill::copy::clean;
use crate::upgrade::state::state_path;

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
enum Status {
    Pass,
    Warn,
    Fail,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Pass => "pass",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }
}

/// A local change that --fix makes after confirmation. It never logs in or out and never edits
/// hosts.yml.
struct Repair {
    what: String,
    run: Box<dyn Fn() -> std::result::Result<(), String> + Send>,
}

struct Check {
    /// Stable; the check of a host ends in @<host>.
    id: String,
    status: Status,
    summary: String,
    /// What to do about a warning or a failure; empty for a pass.
    fix: String,
    repair: Option<Repair>,
}

impl Check {
    fn new(status: Status, id: String, summary: String, fix: String) -> Check {
        Check {
            id,
            status,
            summary,
            fix,
            repair: None,
        }
    }

    fn pass(id: impl Into<String>, summary: impl Into<String>) -> Check {
        Check::new(Status::Pass, id.into(), summary.into(), String::new())
    }

    fn warn(id: impl Into<String>, summary: impl Into<String>, fix: impl Into<String>) -> Check {
        Check::new(Status::Warn, id.into(), summary.into(), fix.into())
    }

    fn fail(id: impl Into<String>, summary: impl Into<String>, fix: impl Into<String>) -> Check {
        Check::new(Status::Fail, id.into(), summary.into(), fix.into())
    }
}

pub struct Report {
    checks: Vec<Check>,
    /// The logins and full names the checks saw, for `ytrack feedback` to scrub. Never printed.
    pub people: Vec<String>,
}

impl Report {
    fn overall(&self) -> Status {
        let all = self.checks.iter().map(|c| c.status);
        all.fold(Status::Pass, |a, b| if b > a { b } else { a })
    }

    fn count(&self, status: Status) -> usize {
        self.checks.iter().filter(|c| c.status == status).count()
    }

    fn repairs(&self) -> Vec<&Repair> {
        let all = self.checks.iter().filter_map(|c| c.repair.as_ref());
        all.collect()
    }

    /// The report as --json prints it.
    pub fn json(&self) -> String {
        let text = |s: &str| {
            let mut out = vec![];
            json_str(&mut out, s);
            String::from_utf8_lossy(&out).into_owned()
        };
        let checks: Vec<String> = self
            .checks
            .iter()
            .map(|c| {
                let members = [
                    ("id", &*c.id),
                    ("status", c.status.name()),
                    ("summary", &c.summary),
                    ("fix", &c.fix),
                ];
                let members = members.map(|(k, v)| format!("      \"{k}\": {}", text(v)));
                format!("    {{\n{}\n    }}", members.join(",\n"))
            })
            .collect();
        format!(
            "{{\n  \"checks\": [\n{}\n  ],\n  \"overall\": \"{}\"\n}}\n",
            checks.join(",\n"),
            self.overall().name()
        )
    }

    fn render(&self, color: bool, fixed: bool) -> String {
        let mut out = String::new();
        for c in &self.checks {
            let symbol = match c.status {
                Status::Pass => paint(color, Style::Green, "✓"),
                Status::Warn => paint(color, Style::Yellow, "!"),
                Status::Fail => paint(color, Style::Red, "X"),
            };
            out += &format!("{symbol} {}\n", sanitize(&c.summary, false));
            if !c.fix.is_empty() {
                let fix = paint(color, Style::Bold, &sanitize(&c.fix, false));
                out += &format!("  fix: {fix}\n");
            }
        }
        let (all, warned) = (self.checks.len(), self.count(Status::Warn));
        let failed = self.count(Status::Fail);
        out += &format!(
            "\n{all} checks: {} passed, {warned} warning(s), {failed} failed\n",
            all - warned - failed
        );
        let repairs = self.repairs().len();
        if repairs > 0 && !fixed {
            out += &format!("`ytrack doctor --fix` can repair {repairs} of them.\n");
        }
        out
    }
}

/// A path with the home directory as ~: shorter and less personal.
fn tilde(p: &Path) -> String {
    let p = p.to_string_lossy();
    let Ok(home) = home() else {
        return p.into();
    };
    if p == home {
        return "~".into();
    }
    let below = p.strip_prefix(&home);
    match below.and_then(|rest| rest.strip_prefix(MAIN_SEPARATOR)) {
        Some(rest) => format!("~{MAIN_SEPARATOR}{rest}"),
        None => p.into(),
    }
}

/// The folder that holds `p`, from its text alone: "." for a bare name and "/" for itself.
fn parent(p: &Path) -> PathBuf {
    match p.parent() {
        Some(dir) if dir.as_os_str().is_empty() => ".".into(),
        Some(dir) => dir.into(),
        None if p.as_os_str().is_empty() => ".".into(),
        None => p.into(),
    }
}

/// A directory as its own variable names it, or cleaned when it was put together.
fn named_by(var: &str, dir: PathBuf) -> PathBuf {
    if env(var).is_empty() {
        clean(&dir)
    } else {
        dir
    }
}

/// Makes every check and changes nothing. With `all_hosts` it also asks the hosts that `auth paths`
/// ties to other folders.
fn examine(app: &App, all_hosts: bool) -> Report {
    let config = Config::load();
    let known = config.as_ref().ok();
    let state = state_path().map(|p| clean(&p)).unwrap_or_default();
    let mut checks = vec![
        install::binary(app.version),
        install::version(app.version, known, &state),
        install::upgrades(app.version, known, &state),
    ];
    let mut people = vec![];
    if let Ok(dir) = config_dir() {
        let dir = named_by("YTRACK_CONFIG_DIR", dir);
        checks.push(files::check("files.config", "config folder", &dir, true));
    }
    if let Ok(dir) = state_dir() {
        let dir = clean(&dir);
        checks.push(files::check("files.state", "state folder", &dir, false));
    }
    if let Some(dir) = cache_dir() {
        let dir = named_by("YTRACK_CACHE_DIR", dir);
        checks.push(files::check("files.cache", "cache folder", &dir, false));
    }
    match &config {
        Ok(c) => hosts::check(app, c, all_hosts, &mut checks, &mut people),
        Err(e) => checks.push(Check::fail(
            "files.config.read",
            format!("cannot read the configuration: {}", e.message()),
            "fix or move the file the error names; `ytrack auth login` writes hosts.yml again",
        )),
    }
    checks.push(agent::skill(app.version));
    checks.push(agent::completion());
    Report { checks, people }
}

/// The checks for `ytrack feedback`.
pub fn report(app: &App) -> Report {
    examine(app, false)
}

/// Lists the repairs, asks unless `yes`, and makes them. Says whether there were any.
fn repair(app: &App, r: &Report, yes: bool) -> Result<bool> {
    let todo = r.repairs();
    if todo.is_empty() {
        eprintln!("Nothing to repair.");
        return Ok(false);
    }
    eprintln!("Repairs:");
    for repair in &todo {
        eprintln!("  - {}", sanitize(&repair.what, false));
    }
    if !yes {
        if !app.io.can_prompt() {
            return usage("--fix needs confirmation; pass --yes to apply the repairs above");
        }
        let question = format!("Apply {} repair(s)?", todo.len());
        if !answered(prompt::terminal().confirm(&question))? {
            return Err(Fault::Cancelled);
        }
    }
    for repair in todo {
        let what = sanitize(&repair.what, false);
        // The Go build colors these by what stdout can do.
        match (repair.run)() {
            Ok(()) => eprintln!("{} {what}", paint(app.io.color, Style::Green, "✓")),
            Err(e) => eprintln!(
                "{} {what}: {}",
                paint(app.io.color, Style::Red, "X"),
                sanitize(&e, false)
            ),
        }
    }
    Ok(true)
}

/// Runs the command.
pub fn run(app: &App, _path: &str, p: &Parsed) -> Result<()> {
    p.no_args()?;
    let (fix, all_hosts) = (p.on("fix"), p.on("all-hosts"));
    if p.on("yes") && !fix {
        return usage("--yes applies only with --fix");
    }
    let mut r = examine(app, all_hosts);
    if fix && repair(app, &r, p.on("yes"))? {
        r = examine(app, all_hosts);
    }
    let text = if p.on("json") {
        r.json()
    } else {
        r.render(app.io.color, fix)
    };
    print(text.as_bytes())?;
    // The report already says what is wrong, so only the exit code is left.
    if r.overall() == Status::Fail {
        return Err(Fault::Silent(1));
    }
    Ok(())
}
