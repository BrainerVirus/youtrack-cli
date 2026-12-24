//! `ytrack skill`: the embedded agent skill and its installed copies.

mod copy;
mod registry;
mod version;

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::App;
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::{Parsed, command_path};
use crate::output::{Style, Table, json_str, paint, print, sanitize};
use copy::{Lock, NAME, Trouble, absolute, clean, install, lock, render, uninstall};
use registry::{Action, Copy, Places, Registry, State, home};

const NONE_RECORDED: &str =
    "No installed copies of the ytrack skill are recorded; run `ytrack skill install`.";

/// Runs the command at `path`.
pub fn run(app: &App, path: &str, p: &Parsed) -> Result<()> {
    if let Some(arg) = p.args.first() {
        return usage(format!(
            "unexpected argument {} for {}",
            quoted(arg),
            quoted(&command_path(path))
        ));
    }
    match path {
        "skill print" => print(render(app.version).as_bytes()),
        "skill install" => install_all(app, p),
        "skill list" => list(app, p),
        "skill sync" => sync(app, p),
        "skill uninstall" => remove(app, p),
        _ => Err(Fault::Other(format!("unknown command `ytrack {path}`"))),
    }
}

/// Brings the installed copies to this version before the command at `path` runs. The skill
/// commands manage the copies themselves; doctor and feedback report the state as found.
#[allow(dead_code)] // main.rs calls it once the update checks are ported.
pub fn refresh(app: &App, path: &str) {
    let own = matches!(
        path.split(' ').next(),
        Some("" | "skill" | "doctor" | "feedback")
    );
    if !own && let Ok(places) = Places::from_env() {
        registry::refresh(&places, app.version);
    }
}

fn done(app: &App, msg: &str) {
    eprintln!("{} {msg}", paint(app.io.err_color, Style::Green, "✓"));
}

/// Waits a little for another ytrack that is syncing the copies, then goes on without the lock.
fn take_lock(places: &Places) -> Option<Lock> {
    lock(&places.lock(), Duration::from_secs(3))
}

/// Opens the registry under its lock, saving any copies it adopted on the way.
fn open(places: &Places) -> Result<(Registry<'_>, Option<Lock>)> {
    let lock = take_lock(places);
    let mut r = Registry::open(places).map_err(Fault::Other)?;
    if r.adopted {
        let _ = r.save();
    }
    Ok((r, lock))
}

fn places() -> Result<Places> {
    Places::from_env().map_err(Fault::Other)
}

/// A leading "~", which most shells leave alone in --dir=~/x, as the home directory.
fn expand_home(dir: &str) -> PathBuf {
    match dir.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', std::path::MAIN_SEPARATOR]) => {
            let rest = rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]);
            home().map_or(dir.into(), |h| clean(&h.join(rest)))
        }
        _ => dir.into(),
    }
}

/// A JSON string as Go's encoder writes it by default, with HTML's characters escaped.
fn json_html(s: &str) -> String {
    let mut out = vec![];
    json_str(&mut out, s);
    String::from_utf8_lossy(&out)
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
}

fn json_path(p: &Path) -> String {
    json_html(&p.to_string_lossy())
}

fn install_all(app: &App, p: &Parsed) -> Result<()> {
    let dirs = match p.text("dir") {
        "" if p.changed("dir") => {
            return usage("`--dir` needs a directory, e.g. --dir ~/.claude/skills");
        }
        "" => {
            // Only the home directory matters here: a state directory is not needed to install.
            let home = home().map_err(Fault::Other)?;
            let state = PathBuf::new();
            Places { home, state }.default_dirs()
        }
        dir => vec![expand_home(dir)],
    };
    let (mut installed, mut failed) = (vec![], vec![]);
    for dir in dirs {
        let path = match install(&dir, app.version, true) {
            Ok(path) => path,
            Err(e @ Trouble::Foreign(_)) => {
                failed.push(format!("{}; remove it or choose another --dir", e.text()));
                continue;
            }
            Err(e) => {
                failed.push(format!(
                    "installing the skill into {}: {}",
                    dir.display(),
                    e.text()
                ));
                continue;
            }
        };
        if p.on("json") {
            let version = json_html(app.version);
            print(format!("{{\"path\":{},\"version\":{version}}}\n", json_path(&path)).as_bytes())?;
        } else {
            print(format!("{}\n", path.display()).as_bytes())?;
        }
        installed.extend(path.parent().map(Path::to_path_buf));
    }
    record(&installed, app.version);
    if !failed.is_empty() {
        return Err(Fault::Other(failed.join("\n")));
    }
    done(app, &format!("Installed the ytrack skill {}", app.version));
    Ok(())
}

/// Lists the directories just written and stamps the registry with their version, so an older
/// ytrack never rewrites them. Best-effort: without it, the copies are only not kept up to date.
fn record(dirs: &[PathBuf], version: &str) {
    if dirs.is_empty() {
        return;
    }
    let Ok(places) = Places::from_env() else {
        return;
    };
    let _lock = take_lock(&places);
    let Ok(mut r) = Registry::open(&places) else {
        return;
    };
    let mut changed = r.adopted || r.listed.synced != version;
    r.listed.synced = version.into();
    for dir in dirs {
        changed |= r.record(dir);
    }
    if changed {
        let _ = r.save();
    }
}

fn list(app: &App, p: &Parsed) -> Result<()> {
    let places = places()?;
    let copies = {
        let (r, _lock) = open(&places)?;
        r.copies(app.version)
    };
    if p.on("json") {
        let rows: Vec<String> = copies
            .iter()
            .map(|c| {
                format!(
                    "{{\"dir\":{},\"path\":{},\"version\":{},\"state\":\"{}\",\"managed\":{}}}",
                    json_path(&c.dir),
                    json_path(&c.path),
                    json_html(&c.version),
                    c.state.name(),
                    c.managed
                )
            })
            .collect();
        return print(format!("[{}]\n", rows.join(",")).as_bytes());
    }
    if copies.is_empty() {
        eprintln!("{NONE_RECORDED}");
        return Ok(());
    }
    let mut table = Table::new(&app.io, &["dir", "version", "state", "updates"]);
    for c in &copies {
        table.cell(&c.dir.to_string_lossy(), Style::Plain);
        table.cell(&c.version, Style::Plain);
        table.cell(c.state.name(), Style::Plain);
        table.cell(if c.managed { "auto" } else { "manual" }, Style::Plain);
    }
    print(&table.render())?;
    hints(app, &copies);
    Ok(())
}

/// Says how to bring stale and missing copies in line.
fn hints(app: &App, copies: &[Copy]) {
    for c in copies {
        if c.state == State::Stale && !c.managed {
            let dir = sanitize(&c.dir.to_string_lossy(), false);
            eprintln!(
                "{dir} is in a repository and holds the skill {}; update it with `ytrack skill install --dir {dir}`",
                sanitize(&c.version, false)
            );
        }
    }
    if copies.iter().any(|c| c.state == State::Stale && c.managed) {
        eprintln!("Run `ytrack skill sync` to update the stale copies in your home directory now.");
    }
    if let Some(c) = copies.iter().rfind(|c| c.state == State::Newer) {
        eprintln!(
            "A newer ytrack ({}) installed some copies; this ytrack ({}) leaves them alone. Upgrade with `ytrack upgrade`.",
            sanitize(&c.version, false),
            sanitize(app.version, false)
        );
    }
    if copies.iter().any(|c| c.state == State::Missing) {
        eprintln!(
            "`ytrack skill sync` forgets the missing copies; `ytrack skill install --dir <dir>` puts one back."
        );
    }
}

fn sync(app: &App, p: &Parsed) -> Result<()> {
    let places = places()?;
    let (mut r, _lock) = open(&places)?;
    if r.listed.dirs.is_empty() {
        eprintln!("{NONE_RECORDED}");
        return Ok(());
    }
    let before = r.listed.clone();
    let results = r.sync(app.version, p.on("force"), true);
    if r.listed != before
        && let Err(e) = r.save()
    {
        eprintln!(
            "warning: could not save the list of skill copies: {}",
            sanitize(&e, false)
        );
    }
    let mut failed = vec![];
    for (c, action) in &results {
        let version = match action {
            Action::Dropped => "(missing)",
            _ => &c.version,
        };
        if let Action::Failed(e) = action {
            failed.push(format!("updating {}: {}", c.path.display(), e.text()));
        }
        let path = sanitize(&c.path.to_string_lossy(), true);
        let line = format!("{}\t{path}\t{}\n", action.name(), sanitize(version, true));
        print(line.as_bytes())?;
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(Fault::Other(failed.join("\n")))
    }
}

fn remove(app: &App, p: &Parsed) -> Result<()> {
    let dir = p.text("dir");
    if dir.is_empty() {
        return usage("`--dir` is required, e.g. --dir ~/.cursor/skills");
    }
    let root = absolute(&expand_home(dir)).map_err(|e| Fault::Other(e.text()))?;
    let removed = uninstall(&root).map_err(|e| {
        Fault::Other(match e {
            Trouble::Foreign(_) => e.text(),
            e => format!("removing the skill: {}", e.text()),
        })
    })?;
    let places = places()?;
    let (mut r, _lock) = open(&places)?;
    if r.forget(&root) {
        r.save()
            .map_err(|e| Fault::Other(format!("forgetting {}: {e}", root.display())))?;
    }
    if removed {
        done(app, &format!("Removed {}", root.join(NAME).display()));
    } else {
        eprintln!("No ytrack skill in {}", root.display());
    }
    Ok(())
}
