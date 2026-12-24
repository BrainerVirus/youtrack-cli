//! The folders ytrack keeps its files in.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{Check, Repair, parent, tilde};
use crate::config::os_error;
use crate::skill::copy::clean;
use crate::upgrade::files::dir_writable;

/// Checks that `dir`, where ytrack keeps `what`, can be read and written. A missing one is fine
/// when it can be created. With `private`, other users must not be able to read the config files.
pub fn check(id: &str, what: &str, dir: &Path, private: bool) -> Check {
    let shown = format!("{what} {}", tilde(dir));
    match std::fs::metadata(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let above = existing_parent(dir);
            if dir_writable(&above) {
                return Check::pass(id, format!("{shown} (created on first use)"));
            }
            let above_name = tilde(&above);
            let why = format!("{shown} does not exist and {above_name} is not writable");
            return Check::fail(id, why, write_fix(&above));
        }
        Err(e) => {
            let why = format!("{shown}: stat {}: {}", dir.display(), os_error(&e));
            return Check::fail(id, why, write_fix(dir));
        }
        Ok(info) if !info.is_dir() => {
            let why = format!("{shown} is a file, not a folder");
            return Check::fail(id, why, format!("move {} away", tilde(dir)));
        }
        Ok(_) => {}
    }
    if let Err(e) = std::fs::read_dir(dir) {
        let why = format!("open {}: {}", dir.display(), os_error(&e));
        return Check::fail(id, format!("{shown} cannot be read: {why}"), write_fix(dir));
    }
    if !dir_writable(dir) {
        return Check::fail(id, format!("{shown} is not writable"), write_fix(dir));
    }
    let good = Check::pass(id, format!("{shown} is readable and writable"));
    if private { closed(good, dir) } else { good }
}

/// Whether other users have any access to a file. Windows has no such permissions.
fn open_to_others(path: &Path) -> bool {
    #[cfg(unix)]
    if let Ok(info) = std::fs::metadata(path) {
        return std::os::unix::fs::PermissionsExt::mode(&info.permissions()) & 0o077 != 0;
    }
    let _ = path;
    false
}

fn close(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    let _ = path;
    Ok(())
}

/// `good`, unless other users can read a config file: a warning, or a failure for the one that
/// holds tokens.
fn closed(good: Check, dir: &Path) -> Check {
    const TOKENS: &str = "credentials.yml";
    let open: Vec<PathBuf> = ["hosts.yml", "config.yml", TOKENS]
        .iter()
        .map(|name| clean(&dir.join(name)))
        .filter(|p| open_to_others(p))
        .collect();
    if open.is_empty() {
        return good;
    }
    let names: Vec<String> = open.iter().map(|p| tilde(p)).collect();
    let commands: Vec<String> = names.iter().map(|p| format!("chmod 600 {p}")).collect();
    let fix = commands.join(" && ");
    let why = format!(
        "{}: other users can read {}",
        good.summary,
        names.join(", ")
    );
    let mut c = if open.iter().any(|p| p.ends_with(TOKENS)) {
        Check::fail(good.id, why, &fix)
    } else {
        Check::warn(good.id, why, &fix)
    };
    c.repair = Some(Repair {
        what: format!("restrict permissions: {fix}"),
        run: Box::new(move || {
            let failed: Vec<String> = open
                .iter()
                .filter(|p| open_to_others(p))
                .filter_map(|p| Some((p, close(p).err()?)))
                .map(|(p, e)| format!("chmod {}: {}", p.display(), os_error(&e)))
                .collect();
            if failed.is_empty() {
                Ok(())
            } else {
                Err(failed.join("\n"))
            }
        }),
    });
    c
}

fn write_fix(dir: &Path) -> String {
    if cfg!(windows) {
        return format!("give your account write access to {}", tilde(dir));
    }
    format!("chmod u+rwx {} (or chown it to your user)", tilde(dir))
}

/// The closest folder above `dir` that exists.
fn existing_parent(dir: &Path) -> PathBuf {
    let mut dir = clean(dir);
    loop {
        let above = parent(&dir);
        if above.exists() || above == dir {
            return above;
        }
        dir = above;
    }
}
