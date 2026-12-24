//! The installed binary, the upgrade lock and the files written next to them.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::interrupt;

/// The age after which a lock is taken to be left by a crashed upgrade.
const LOCK_STALE: Duration = Duration::from_secs(30 * 60);

/// An I/O error as Go words it, e.g. "permission denied".
pub fn go_io(e: &io::Error) -> String {
    let text = e.to_string();
    let text = text.split(" (os error").next().unwrap_or_default();
    let mut chars = text.chars();
    chars.next().map_or(String::new(), |c| {
        c.to_lowercase().collect::<String>() + chars.as_str()
    })
}

fn mode(options: &mut OpenOptions, mode: u32) {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, mode);
    #[cfg(not(unix))]
    let _ = (options, mode);
}

/// A new file that only this user can read, and execute when `executable`.
pub fn create_new(path: &Path, executable: bool) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    mode(&mut o, if executable { 0o700 } else { 0o600 });
    o.open(path)
}

pub fn private_dir(path: &Path, parents: bool) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(parents);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(path)
}

/// Runs `make` on unused names until one does not exist yet. The names only avoid collisions:
/// `make` must refuse an existing file.
fn unused<T>(
    dir: &Path,
    prefix: &str,
    suffix: &str,
    make: impl Fn(&Path) -> io::Result<T>,
) -> io::Result<(PathBuf, T)> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let mut tries = 0;
    loop {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            "{prefix}{}-{nanos}-{n}{suffix}",
            std::process::id()
        ));
        match make(&path) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists && tries < 100 => tries += 1,
            made => return made.map(|m| (path, m)),
        }
    }
}

/// A file or directory that is removed when it goes out of scope.
pub struct Temp(pub PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0).or_else(|_| fs::remove_dir_all(&self.0));
    }
}

/// Only the tests and the test build's verifier need one.
#[cfg(any(test, ytrack_test_verifier))]
pub fn temp_dir_in(dir: &Path, prefix: &str) -> io::Result<Temp> {
    unused(dir, prefix, "", |p| private_dir(p, false)).map(|(path, ())| Temp(path))
}

/// Writes a file readable by this user only through a rename, so readers never see half of it.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    private_dir(dir, true)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let (tmp, mut f) = unused(dir, &format!(".{name}."), "", |p| create_new(p, false))?;
    let tmp = Temp(tmp);
    f.write_all(data)?;
    drop(f);
    fs::rename(&tmp.0, path)
}

/// The running binary, as it was started and with symlinks resolved.
pub fn executable() -> io::Result<(PathBuf, PathBuf)> {
    let exe = std::env::current_exe()?;
    // Linux names a binary replaced while it runs "<path> (deleted)".
    let exe = match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(path) if cfg!(target_os = "linux") => path.into(),
        _ => exe,
    };
    let resolved = match fs::canonicalize(&exe) {
        // Windows resolves to a verbatim path, which other programs do not take.
        Ok(p) => match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            Some(plain) if plain.as_bytes().get(1) == Some(&b':') => plain.into(),
            _ => p,
        },
        Err(_) => exe.clone(),
    };
    Ok((exe, resolved))
}

/// Whether a file can be created in `dir`, as replacing the binary needs.
pub fn dir_writable(dir: &Path) -> bool {
    unused(dir, ".ytrack-write-test-", "", |p| create_new(p, false))
        .map(|(path, _)| Temp(path))
        .is_ok()
}

fn old_binary(exe: &Path) -> PathBuf {
    let mut old = exe.as_os_str().to_owned();
    old.push(".old");
    old.into()
}

/// Deletes the binary that the previous Windows upgrade moved aside.
pub fn remove_old(exe: &Path) {
    let _ = fs::remove_file(old_binary(exe));
}

/// Why a binary was not replaced: its candidate was refused, or the file system failed.
pub enum NotReplaced {
    Refused(String),
    Failed(String),
}

/// Replaces the file at `exe` with `data`, keeping its permissions. The candidate is written next
/// to it, passes `check`, and is renamed over it, so `exe` is always a whole binary.
pub fn replace_executable(
    exe: &Path,
    data: &[u8],
    check: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), NotReplaced> {
    let failed = |e: io::Error| NotReplaced::Failed(go_io(&e));
    let perms = fs::metadata(exe)
        .map_err(|e| NotReplaced::Failed(format!("stat {}: {}", exe.display(), go_io(&e))))?
        .permissions();
    let dir = exe.parent().unwrap_or(Path::new("."));
    let base = exe.file_name().unwrap_or_default().to_string_lossy();
    // The extension stays last, so Windows runs the candidate.
    let ext = base.rfind('.').map_or("", |i| &base[i..]);
    let (path, mut f) = unused(dir, &format!(".{base}.new-"), ext, |p| create_new(p, false))
        .map_err(|e| {
            NotReplaced::Failed(format!("cannot write to {}: {}", dir.display(), go_io(&e)))
        })?;
    let tmp = Temp(path);
    let _guard = interrupt::remove_on_signal(&tmp.0);
    f.write_all(data)
        .and_then(|()| f.sync_all())
        .map_err(failed)?;
    drop(f);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = perms.mode() & 0o777 | 0o100;
        fs::set_permissions(&tmp.0, fs::Permissions::from_mode(mode)).map_err(failed)?;
    }
    #[cfg(not(unix))]
    let _ = perms;
    check(&tmp.0).map_err(NotReplaced::Refused)?;
    if !cfg!(windows) {
        return fs::rename(&tmp.0, exe).map_err(failed);
    }
    // Windows cannot overwrite a running executable, but can rename it.
    remove_old(exe);
    let old = old_binary(exe);
    fs::rename(exe, &old).map_err(|e| {
        NotReplaced::Failed(format!("moving the running binary aside: {}", go_io(&e)))
    })?;
    fs::rename(&tmp.0, exe).map_err(|e| {
        let kept = match fs::rename(&old, exe) {
            Ok(()) => String::new(),
            Err(_) => format!(" (the previous one is at {})", old.display()),
        };
        NotReplaced::Failed(format!("installing the new binary: {}{kept}", go_io(&e)))
    })
}

fn stale(path: &Path) -> Option<bool> {
    let changed = fs::metadata(path).ok()?.modified().ok()?;
    // A time in the future is not stale.
    Some(changed.elapsed().is_ok_and(|age| age >= LOCK_STALE))
}

pub fn lock_held(path: &Path) -> bool {
    stale(path) == Some(false)
}

pub struct Lock {
    _file: Temp,
    _guard: interrupt::Guard,
}

/// Takes the lock that Go and Rust upgrades share, replacing one a crash left behind.
pub fn lock(path: &Path) -> Result<Lock, String> {
    if let Some(dir) = path.parent() {
        private_dir(dir, true).map_err(|e| format!("mkdir {}: {}", dir.display(), go_io(&e)))?;
    }
    if stale(path) == Some(true) {
        let _ = fs::remove_file(path);
    }
    let mut f = create_new(path, false).map_err(|e| {
        if e.kind() == ErrorKind::AlreadyExists {
            format!("another ytrack upgrade is running ({})", path.display())
        } else {
            format!("open {}: {}", path.display(), go_io(&e))
        }
    })?;
    let held = Lock {
        _file: Temp(path.into()),
        _guard: interrupt::remove_on_signal(path),
    };
    let _ = writeln!(f, "{}", std::process::id());
    Ok(held)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> Temp {
        temp_dir_in(&std::env::temp_dir(), "ytrack-test-").unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn given_a_refused_candidate_the_installed_file_stays() {
        let dir = scratch();
        let exe = dir.0.join("ytrack");
        fs::write(&exe, "old").unwrap();
        let seen = std::cell::RefCell::new(String::new());
        let done = replace_executable(&exe, b"new", |c| {
            seen.replace(fs::read_to_string(c).unwrap());
            Err("no".into())
        });
        assert!(matches!(done, Err(NotReplaced::Refused(m)) if m == "no"));
        assert_eq!(seen.into_inner(), "new");
        assert_eq!(fs::read_to_string(&exe).unwrap(), "old");
        assert_eq!(names(&dir.0), ["ytrack"]);
    }

    #[cfg(unix)]
    #[test]
    fn given_an_accepted_candidate_it_replaces_the_file_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch();
        let exe = dir.0.join("ytrack");
        fs::write(&exe, "old").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(replace_executable(&exe, b"new", |_| Ok(())).is_ok());
        assert_eq!(fs::read_to_string(&exe).unwrap(), "new");
        let mode = fs::metadata(&exe).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(names(&dir.0), ["ytrack"]);
    }

    #[test]
    fn given_a_lock_it_refuses_a_second_upgrade_until_the_lock_is_half_an_hour_old() {
        let dir = scratch();
        let path = dir.0.join("state/upgrade.lock");
        let first = lock(&path).ok().unwrap();
        assert!(lock_held(&path));
        let why = lock(&path).err().unwrap();
        assert_eq!(
            why,
            format!("another ytrack upgrade is running ({})", path.display())
        );
        drop(first);
        assert!(!path.exists() && !lock_held(&path));

        let crashed = create_new(&path, false).unwrap();
        crashed
            .set_modified(SystemTime::now() - LOCK_STALE)
            .unwrap();
        assert!(!lock_held(&path));
        assert!(lock(&path).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn given_a_state_directory_that_is_missing_it_writes_private_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch();
        let path = dir.0.join("a/state.yml");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
        assert_eq!((mode(&path), mode(&dir.0.join("a"))), (0o600, 0o700));
        assert_eq!(names(&dir.0.join("a")), ["state.yml"]);
    }
}
