//! The agent skill copies and shell completion.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{Check, Repair, parent, tilde};
use crate::completion::script;
use crate::config::{env, home, os_error, write_file_atomic};
use crate::skill::copy::{clean, lock, mkdir_all};
use crate::skill::registry::{Action, Places, Registry, State};
use crate::upgrade::version::is_release;

/// Compares the recorded skill copies with this ytrack. A sync repairs those in the home directory;
/// a copy in a repository is the repository's and is only reported.
pub fn skill(version: &str) -> Check {
    const ID: &str = "skill";
    if !is_release(version) {
        return Check::pass(ID, "development build: skill copies not compared");
    }
    let copies = Places::from_env().and_then(|places| Ok(Registry::open(&places)?.copies(version)));
    let copies = match copies {
        Ok(copies) => copies,
        Err(e) => {
            let why = format!("cannot read the list of skill copies: {e}");
            return Check::warn(ID, why, "ytrack skill list");
        }
    };
    if copies.is_empty() {
        let none = "no agent skill copies recorded (`ytrack skill install` adds one)";
        return Check::pass(ID, none);
    }
    let (mut synced, mut manual, mut current) = (vec![], vec![], 0);
    for c in &copies {
        if matches!(c.state, State::Current | State::Newer) {
            current += 1;
        } else if c.managed || c.state == State::Missing {
            let found = format!("{} {}", c.state.name(), c.version);
            synced.push(format!("{} ({})", tilde(&c.path), found.trim()));
        } else {
            manual.push(tilde(&c.dir));
        }
    }
    let all = copies.len();
    let mut summary = format!("{current} of {all} skill copies at {version} or newer");
    if synced.is_empty() && manual.is_empty() {
        return Check::pass(ID, summary);
    }
    let (mut fixes, mut repair) = (vec![], None);
    if !synced.is_empty() {
        summary += &format!("; out of date: {}", synced.join(", "));
        fixes.push("ytrack skill sync".to_string());
        let version = version.to_string();
        repair = Some(Repair {
            what: "refresh the skill copies in your home directory (ytrack skill sync)".into(),
            run: Box::new(move || sync(&version)),
        });
    }
    if !manual.is_empty() {
        summary += &format!("; repository copies out of date: {}", manual.join(", "));
        let install = |dir| format!("ytrack skill install --dir {dir}");
        fixes.extend(manual.iter().map(install));
    }
    let mut c = Check::warn(ID, summary, fixes.join("; "));
    c.repair = repair;
    c
}

/// `ytrack skill sync`: rewrites the managed copies and forgets the missing ones.
fn sync(version: &str) -> Result<(), String> {
    let places = Places::from_env()?;
    let Some(_lock) = lock(&places.lock(), Duration::from_secs(10)) else {
        return Err("another ytrack is updating the skill copies; try again".into());
    };
    let mut r = Registry::open(&places)?;
    let mut failed: Vec<String> = r
        .sync(version, false, true)
        .iter()
        .filter_map(|(c, action)| match action {
            Action::Failed(e) => Some(format!("updating {}: {}", tilde(&c.path), e.text())),
            _ => None,
        })
        .collect();
    failed.extend(r.save().err());
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("\n"))
    }
}

/// Where a shell's completion script goes.
struct Target {
    shell: &'static str,
    /// Where --fix writes it, as install.sh does.
    install: PathBuf,
    /// Where else it may be already.
    found: Vec<PathBuf>,
    /// What makes the shell load it.
    enable: String,
}

/// The target for $SHELL; None for a shell or a system without this check.
fn target() -> Option<Target> {
    if cfg!(windows) {
        return None;
    }
    let home = home().ok()?;
    let base = |var: &str, below: &str| match env(var) {
        dir if dir.is_empty() => Path::new(&home).join(below),
        dir => dir.into(),
    };
    let data = |file: &str| clean(&base("XDG_DATA_HOME", ".local/share").join(file));
    let brew = |file: &str| {
        ["/opt/homebrew", "/usr/local", "/home/linuxbrew/.linuxbrew"]
            .map(|dir| Path::new(dir).join(file))
    };
    let shell = env("SHELL");
    Some(match Path::new(&shell).file_name()?.to_str()? {
        "zsh" => {
            let install = data("zsh/site-functions/_ytrack");
            let dir = tilde(&parent(&install));
            let mut found = vec![
                "/usr/share/zsh/site-functions/_ytrack".into(),
                "/usr/share/zsh/vendor-completions/_ytrack".into(),
            ];
            let fpath = env("FPATH");
            if !fpath.is_empty() {
                found.extend(std::env::split_paths(&fpath).map(|d| clean(&d.join("_ytrack"))));
            }
            found.extend(brew("share/zsh/site-functions/_ytrack"));
            Target {
                shell: "zsh",
                install,
                found,
                enable: format!(
                    "unless {dir} is in $fpath, add `fpath=({dir} $fpath)` before `compinit` in \
                     ~/.zshrc"
                ),
            }
        }
        "bash" => {
            let mut found = vec![
                "/usr/share/bash-completion/completions/ytrack".into(),
                "/etc/bash_completion.d/ytrack".into(),
            ];
            let own = brew("etc/bash_completion.d/ytrack");
            let shared = brew("share/bash-completion/completions/ytrack");
            found.extend(own.into_iter().zip(shared).flat_map(|(a, b)| [a, b]));
            Target {
                shell: "bash",
                install: data("bash-completion/completions/ytrack"),
                found,
                enable: "bash-completion (v2) loads it in new shells".into(),
            }
        }
        "fish" => {
            let mut found = vec!["/usr/share/fish/vendor_completions.d/ytrack.fish".into()];
            found.extend(brew("share/fish/vendor_completions.d/ytrack.fish"));
            let conf = base("XDG_CONFIG_HOME", ".config");
            Target {
                shell: "fish",
                install: clean(&conf.join("fish/completions/ytrack.fish")),
                found,
                enable: "fish loads it in new shells".into(),
            }
        }
        _ => return None,
    })
}

/// Looks for the completion script of the login shell.
pub fn completion() -> Check {
    const ID: &str = "completion";
    let Some(t) = target() else {
        let why = "shell completion not checked for this shell; see `ytrack completion --help`";
        return Check::pass(ID, why);
    };
    let shell = t.shell;
    let is_file = |p: &&PathBuf| std::fs::metadata(p).is_ok_and(|i| !i.is_dir());
    if let Some(p) = std::iter::once(&t.install).chain(&t.found).find(is_file) {
        return Check::pass(ID, format!("{shell} completion installed at {}", tilde(p)));
    }
    let to = tilde(&t.install);
    let mut c = Check::warn(
        ID,
        format!("{shell} completion is not installed"),
        format!("ytrack completion {shell} > {to}; {}", t.enable),
    );
    c.repair = Some(Repair {
        what: format!("install {shell} completion at {to}"),
        run: Box::new(move || {
            mkdir_all(&parent(&t.install), 0o750).map_err(|e| e.text())?;
            write_file_atomic(&t.install, script(shell).unwrap_or_default().as_bytes())
                .map_err(|e| format!("open {}: {}", t.install.display(), os_error(&e)))
        }),
    });
    c
}
