//! One installed copy of the skill: its contents, and writing and removing it safely while other
//! ytrack processes, of this build or the Go one, do the same.

use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use saphyr::{LoadableYamlNode, MarkedYaml, Scalar, YamlData};

use crate::config::{env_os, os_error};
use crate::fault::quoted;

/// The skill's directory and its frontmatter name.
pub const NAME: &str = "ytrack";
pub const ENTRY: &str = "SKILL.md";

const SKILL: &str = include_str!("../../../skills/ytrack/SKILL.md");

/// The other files of skills/ytrack, each in references/.
const REFERENCES: &[(&str, &str)] = &[
    (
        "api.md",
        include_str!("../../../skills/ytrack/references/api.md"),
    ),
    (
        "attachments.md",
        include_str!("../../../skills/ytrack/references/attachments.md"),
    ),
    (
        "commands.md",
        include_str!("../../../skills/ytrack/references/commands.md"),
    ),
    (
        "hosts.md",
        include_str!("../../../skills/ytrack/references/hosts.md"),
    ),
    (
        "queries.md",
        include_str!("../../../skills/ytrack/references/queries.md"),
    ),
];

/// Why a copy was not written or removed.
#[derive(Debug, PartialEq)]
pub enum Trouble {
    /// The directory holds something that is not the ytrack skill.
    Foreign(PathBuf),
    /// Another install is working on it, and the caller does not wait.
    Busy,
    Other(String),
}

impl Trouble {
    pub fn text(&self) -> String {
        match self {
            Trouble::Foreign(dir) => format!(
                "{} exists and is not the ytrack skill (its {ENTRY} does not say \"name: {NAME}\"); left it untouched",
                dir.display()
            ),
            Trouble::Busy => "another install is updating this skill directory".into(),
            Trouble::Other(msg) => msg.clone(),
        }
    }
}

type Done<T> = Result<T, Trouble>;

/// An I/O error as Go words it: "mkdir /x: permission denied".
fn failed(op: &str, path: &Path, e: &std::io::Error) -> Trouble {
    Trouble::Other(format!("{op} {}: {}", path.display(), os_error(e)))
}

/// Go's ENOTDIR, which on Windows is "path not found".
fn not_a_directory() -> std::io::Error {
    std::io::Error::from_raw_os_error(if cfg!(windows) { 3 } else { 20 })
}

/// The call Go names when it cannot look at a file.
const fn look(op: &'static str) -> &'static str {
    if cfg!(windows) {
        "GetFileAttributesEx"
    } else {
        op
    }
}

/// SKILL.md with metadata.version set to `version`.
pub fn render(version: &str) -> String {
    let line = "\n  version:";
    let at = SKILL.find(line).unwrap_or_default() + line.len();
    let rest = &SKILL[at..];
    let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
    format!("{} {}{}", &SKILL[..at], quoted(version), &rest[end..])
}

/// What ytrack reads of a SKILL.md's frontmatter.
#[derive(Debug, Default, PartialEq)]
pub struct Meta {
    pub name: String,
    pub version: String,
}

/// A scalar's text as written, since Go reads any scalar into a string; None for a list or a
/// mapping.
pub fn scalar(source: &str, y: &MarkedYaml) -> Option<String> {
    Some(match &y.data {
        YamlData::Value(Scalar::Null) => String::new(),
        YamlData::Value(Scalar::String(s)) => s.to_string(),
        YamlData::Value(_) => {
            let (start, end) = (y.span.start.index(), y.span.end.index());
            let text: String = source.chars().skip(start).take(end - start).collect();
            text.trim_end().into()
        }
        YamlData::Tagged(_, inner) => scalar(source, inner)?,
        _ => return None,
    })
}

/// The entries of a mapping, with null as an empty one.
pub fn entries<'a, 'y>(
    source: &str,
    y: &'a MarkedYaml<'y>,
) -> Option<Vec<(String, &'a MarkedYaml<'y>)>> {
    match &y.data {
        YamlData::Value(Scalar::Null) => Some(vec![]),
        YamlData::Mapping(m) => m
            .iter()
            .map(|(k, v)| Some((scalar(source, k)?, v)))
            .collect(),
        _ => None,
    }
}

/// The YAML between the "---" lines a SKILL.md starts with.
fn frontmatter(b: &[u8]) -> Option<&str> {
    let start = b.strip_prefix(b"---").map(|rest| {
        let rest = rest.strip_prefix(b"\r").unwrap_or(rest);
        (rest.first() == Some(&b'\n')).then_some(rest)
    })??;
    let mut at = 0;
    while let Some(nl) = start[at..].iter().position(|c| *c == b'\n') {
        at += nl + 1;
        let line = start[at..].split(|c| *c == b'\n').next()?;
        let end = line.iter().rposition(|c| *c != b'\r').map_or(0, |i| i + 1);
        if &line[..end] == b"---" {
            return std::str::from_utf8(&start[..at]).ok();
        }
    }
    None
}

/// The frontmatter of a SKILL.md; None when it has none or it has another shape.
pub fn parse_meta(b: &[u8]) -> Option<Meta> {
    let source = frontmatter(b)?;
    let docs = MarkedYaml::load_from_str(source).ok()?;
    let mut meta = Meta::default();
    let Some(doc) = docs.first() else {
        return Some(meta);
    };
    for (key, value) in entries(source, doc)? {
        match key.as_str() {
            "name" => meta.name = scalar(source, value)?,
            "description" => {
                scalar(source, value)?;
            }
            "metadata" => {
                for (key, value) in entries(source, value)? {
                    let text = scalar(source, value)?;
                    if key == "version" {
                        meta.version = text;
                    }
                }
            }
            _ => {}
        }
    }
    Some(meta)
}

/// `path` without "." and ".." elements, resolved from its text alone.
pub fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            part => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// `path` made absolute. $PWD names the working directory when it is the right one, so a folder
/// reached through a symlink keeps the name the user knows, as in the Go build.
pub fn absolute(path: &Path) -> Done<PathBuf> {
    if path.is_absolute() {
        return Ok(clean(path));
    }
    let real = std::env::current_dir().map_err(|e| Trouble::Other(os_error(&e)))?;
    let named = PathBuf::from(env_os("PWD"));
    let same = || {
        let of = |p: &Path| std::fs::canonicalize(p).ok();
        of(&named).is_some_and(|p| Some(p) == of(&real))
    };
    let base = if !cfg!(windows) && named.is_absolute() && same() {
        named
    } else {
        real
    };
    Ok(clean(&base.join(path)))
}

/// `path` with every symlink followed, or the element that stopped it.
///
/// std's canonicalize does not name that element, and on Windows gives a `\\?\` path the Go build
/// would not recognize.
pub fn follow(path: &Path) -> Done<PathBuf> {
    let push = |todo: &mut Vec<OsString>, p: &Path| {
        todo.extend(p.components().rev().map(|c| c.as_os_str().to_os_string()));
    };
    let (mut out, mut todo, mut links) = (PathBuf::new(), vec![], 0);
    push(&mut todo, path);
    while let Some(part) = todo.pop() {
        match Path::new(&part).components().next() {
            Some(Component::Normal(_)) => {}
            Some(Component::ParentDir) => {
                out.pop();
                continue;
            }
            Some(Component::CurDir) | None => continue,
            Some(_) => {
                out.push(part);
                continue;
            }
        }
        let next = out.join(part);
        let info =
            std::fs::symlink_metadata(&next).map_err(|e| failed(look("lstat"), &next, &e))?;
        if !info.is_symlink() {
            if !info.is_dir() && !todo.is_empty() {
                return Err(Trouble::Other(os_error(&not_a_directory())));
            }
            out = next;
            continue;
        }
        links += 1;
        if links > 255 {
            return Err(Trouble::Other("EvalSymlinks: too many links".into()));
        }
        let target = std::fs::read_link(&next).map_err(|e| failed("readlink", &next, &e))?;
        push(&mut todo, &target);
    }
    Ok(out)
}

/// Creates `dir` and its missing parents, naming the one that failed.
pub fn mkdir_all(dir: &Path, mode: u32) -> Done<()> {
    match std::fs::metadata(dir) {
        Ok(info) if info.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(failed("mkdir", dir, &not_a_directory()));
        }
        Err(_) => {}
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        mkdir_all(parent, mode)?;
    }
    match mkdir(dir, mode) {
        // Another process may have made it meanwhile.
        Err(_) if dir.is_dir() => Ok(()),
        done => done.map_err(|e| failed("mkdir", dir, &e)),
    }
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn mkdir(dir: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, mode);
    builder.create(dir)
}

/// Creates a file only its owner can read; it must not exist.
fn create(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// A lock older than this is the leftover of a killed process: a sync takes milliseconds.
const LOCK_STALE: Duration = Duration::from_secs(60);

/// A lock file, removed when dropped.
pub struct Lock(PathBuf);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub enum Taken {
    Held(Lock),
    /// Another process has it.
    Busy,
    /// It cannot be made at all, as in a read-only directory.
    Impossible,
}

fn age(path: &Path) -> std::io::Result<Duration> {
    let changed = std::fs::metadata(path)?.modified()?;
    Ok(changed.elapsed().unwrap_or_default())
}

pub fn try_lock(path: &Path) -> Taken {
    if path.parent().is_some_and(|p| mkdir_all(p, 0o700).is_err()) {
        return Taken::Impossible;
    }
    for _ in 0..2 {
        let denied = match create(path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                return Taken::Held(Lock(path.into()));
            }
            Err(e) if e.kind() == ErrorKind::PermissionDenied => true,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
            Err(_) => return Taken::Impossible,
        };
        match age(path) {
            Err(e) if e.kind() == ErrorKind::NotFound && denied => {
                // On Windows, also a lock its holder is deleting: free a moment later.
                return if cfg!(windows) {
                    Taken::Busy
                } else {
                    Taken::Impossible
                };
            }
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Ok(age) if age >= LOCK_STALE => {
                let _ = std::fs::remove_file(path);
            }
            _ => return Taken::Busy,
        }
    }
    Taken::Busy
}

/// Takes the lock, waiting up to `wait` for its holder; None when it stays held or is impossible.
pub fn lock(path: &Path, wait: Duration) -> Option<Lock> {
    let started = Instant::now();
    loop {
        match try_lock(path) {
            Taken::Held(lock) => return Some(lock),
            Taken::Busy if started.elapsed() <= wait => sleep(Duration::from_millis(10)),
            _ => return None,
        }
    }
}

/// The directory to write for `path`: itself, or the target of a symlink there. Also says whether
/// it holds the ytrack skill already; one that holds anything else is an error.
pub fn resolve(path: &Path) -> Done<(PathBuf, bool)> {
    // A SKILL.md that vanishes between the checks is most likely another install swapping its copy
    // in, so look again before calling the directory foreign.
    for _ in 0..5 {
        if let Some(found) = resolve_once(path)? {
            return Ok(found);
        }
    }
    Err(Trouble::Foreign(path.into()))
}

fn resolve_once(path: &Path) -> Done<Option<(PathBuf, bool)>> {
    let mut info = match std::fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Some((path.into(), false))),
        Err(e) => return Err(failed(look("lstat"), path, &e)),
    };
    let mut dir = path.to_path_buf();
    if info.is_symlink() {
        dir = follow(path).map_err(|e| {
            Trouble::Other(format!(
                "{} is a symlink that cannot be followed: {}",
                path.display(),
                e.text()
            ))
        })?;
        info = std::fs::metadata(&dir).map_err(|e| failed(look("stat"), &dir, &e))?;
    }
    let foreign = || Err(Trouble::Foreign(path.into()));
    if !info.is_dir() {
        return foreign();
    }
    match std::fs::read(dir.join(ENTRY)) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Ok(b) if parse_meta(&b).is_some_and(|m| m.name == NAME) => Ok(Some((dir, true))),
        _ => foreign(),
    }
}

/// Starts the name of every temporary directory an install makes.
const STAGE: &str = ".ytrack-skill-";

/// Next to the skill directory, held while one install swaps its copy in.
const INSTALL_LOCK: &str = ".ytrack-install.lock";

/// Another install into the same directory takes milliseconds.
const INSTALL_WAIT: Duration = Duration::from_secs(10);

/// A temporary directory older than this was left by a killed install.
const STAGE_STALE: Duration = Duration::from_secs(600);

/// A directory removed when dropped, if it is still there.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Writes the skill, stamped with `version`, to `<root>/ytrack` and returns that path. A symlink
/// there is followed; a directory there is replaced only when it holds the ytrack skill.
///
/// The copy is written next to the old one and renamed into place, so a failed install changes
/// nothing. When another install holds the directory it waits, or without `wait` gives up at once.
pub fn install(root: &Path, version: &str, wait: bool) -> Done<PathBuf> {
    let root = absolute(root)?;
    mkdir_all(&root, 0o750)?;
    let path = root.join(NAME);
    let beside = |dir: &Path| dir.parent().unwrap_or(&root).to_path_buf();
    let mut dir = resolve(&path)?.0;
    let lock_path = beside(&dir).join(INSTALL_LOCK);
    let held = if wait {
        lock(&lock_path, INSTALL_WAIT)
    } else {
        match try_lock(&lock_path) {
            Taken::Held(lock) => Some(lock),
            Taken::Busy => return Err(Trouble::Busy),
            Taken::Impossible => None,
        }
    };
    if held.is_some() {
        // Another install may have changed the copy meanwhile.
        dir = resolve(&path)?.0;
    }
    let parent = beside(&dir);
    sweep(&parent);
    let (stage, old) = new_stage(&parent)?;
    write_tree(&stage.0, version)?;
    swap_in(&stage.0, &dir, &old.0)?;
    Ok(path)
}

/// Removes what installs killed midway left in `parent`.
fn sweep(parent: &Path) {
    let Ok(found) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in found.flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(STAGE);
        if ours && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let path = entry.path();
            if age(&path).is_ok_and(|age| age > STAGE_STALE) {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
}

/// A new private directory in `parent`, and the free name where the old copy is parked.
fn new_stage(parent: &Path) -> Done<(Scratch, Scratch)> {
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos())
        ^ std::process::id().rotate_left(16);
    loop {
        let stage = parent.join(format!("{STAGE}new-{seed}"));
        match mkdir(&stage, 0o700) {
            Ok(()) => {
                let old = parent.join(format!("{STAGE}old-{seed}"));
                return Ok((Scratch(stage), Scratch(old)));
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => seed = seed.wrapping_add(1),
            Err(e) => return Err(failed("mkdir", &stage, &e)),
        }
    }
}

fn write_tree(dir: &Path, version: &str) -> Done<()> {
    let write = |path: PathBuf, text: &str| {
        create(&path)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .map_err(|e| failed("open", &path, &e))
    };
    write(dir.join(ENTRY), &render(version))?;
    let references = dir.join("references");
    mkdir(&references, 0o750).map_err(|e| failed("mkdir", &references, &e))?;
    for (name, text) in REFERENCES {
        write(references.join(name), text)?;
    }
    Ok(())
}

fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Renames, retrying for a while when Windows refuses because an indexer, an antivirus or another
/// install has the directory open.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let (started, mut backoff) = (Instant::now(), Duration::from_millis(5));
    loop {
        let done = std::fs::rename(from, to);
        let Err(e) = &done else { return done };
        // Access denied, and a sharing violation.
        let transient = cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32));
        if !transient || exists(to) || started.elapsed() > Duration::from_secs(2) {
            return done;
        }
        sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_millis(200));
    }
}

/// Moves `stage` to `dir`, first parking a copy there at `old`. Another process may move `dir` away
/// or put its own copy there at any step, and each such lost race starts the swap again. When
/// `stage` cannot be moved in for another reason, the parked copy goes back.
fn swap_in(stage: &Path, dir: &Path, old: &Path) -> Done<()> {
    let fault = |from: &Path, to: &Path, e: &std::io::Error| {
        Trouble::Other(format!(
            "rename {} {}: {}",
            from.display(),
            to.display(),
            os_error(e)
        ))
    };
    let mut last = String::new();
    for _ in 0..50 {
        if exists(dir)
            && let Err(e) = rename(dir, old)
        {
            if e.kind() != ErrorKind::NotFound && exists(dir) {
                return Err(fault(dir, old, &e));
            }
            last = fault(dir, old, &e).text();
            continue;
        }
        let Err(e) = rename(stage, dir) else {
            return Ok(());
        };
        if e.kind() != ErrorKind::AlreadyExists && !exists(dir) {
            if exists(old) {
                let _ = rename(old, dir);
            }
            return Err(fault(stage, dir, &e));
        }
        last = fault(stage, dir, &e).text();
        let _ = std::fs::remove_dir_all(old);
    }
    Err(Trouble::Other(format!(
        "installing into {}: too many concurrent installs: {last}",
        dir.display()
    )))
}

/// Removes `<root>/ytrack`: a symlink itself, or a directory that holds the ytrack skill. Says
/// whether there was anything to remove.
pub fn uninstall(root: &Path) -> Done<bool> {
    let path = root.join(NAME);
    let info = match std::fs::symlink_metadata(&path) {
        Ok(info) => info,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(failed(look("lstat"), &path, &e)),
    };
    if info.is_symlink() {
        // Windows removes a link to a directory as a directory.
        let removed = std::fs::remove_file(&path).or_else(|e| {
            if cfg!(windows) {
                std::fs::remove_dir(&path)
            } else {
                Err(e)
            }
        });
        return removed
            .map(|()| true)
            .map_err(|e| failed("remove", &path, &e));
    }
    resolve(&path)?;
    std::fs::remove_dir_all(&path)
        .map(|()| true)
        .map_err(|e| failed("unlinkat", &path, &e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_the_skills_folder_every_file_of_it_is_embedded() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../skills/ytrack");
        let names = |dir: &Path| {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(&root), [ENTRY, "references"]);
        let embedded: Vec<&str> = REFERENCES.iter().map(|(name, _)| *name).collect();
        assert_eq!(names(&root.join("references")), embedded);
        for (name, text) in REFERENCES {
            let file = std::fs::read_to_string(root.join("references").join(name)).unwrap();
            assert_eq!(&file, text, "{name}");
        }
    }

    #[test]
    fn given_a_version_only_the_version_line_of_the_skill_changes() {
        let text = render("1.2.3");
        let meta = parse_meta(text.as_bytes()).unwrap();
        assert_eq!((meta.name.as_str(), meta.version.as_str()), (NAME, "1.2.3"));
        let changed: Vec<(&str, &str)> = SKILL
            .lines()
            .zip(text.lines())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(changed, [("  version: \"dev\"", "  version: \"1.2.3\"")]);
        assert_eq!(text.lines().count(), SKILL.lines().count());
    }

    #[test]
    fn given_frontmatter_it_reads_scalars_as_written_and_refuses_other_shapes() {
        let read = |s: &str| parse_meta(s.as_bytes()).map(|m| (m.name, m.version));
        let some = |name: &str, version: &str| Some((name.to_string(), version.to_string()));
        for (text, want) in [
            ("---\nname: ytrack\n---\n", some("ytrack", "")),
            (
                "---\r\nname: ytrack\r\nmetadata:\r\n  version: 1.10\r\n---\r\nx",
                some("ytrack", "1.10"),
            ),
            (
                "---\nname: 'ytrack' # ñandú\ndescription: ñ\nmetadata: {version: 0x10, a: null}\n---",
                some("ytrack", "0x10"),
            ),
            ("---\nmetadata:\n---\n", some("", "")),
            ("---\n---\n", some("", "")),
            ("---\nname: ytrack\n", None),
            ("name: ytrack\n", None),
            ("--- \nname: ytrack\n---\n", None),
            ("---\nname: [ytrack]\n---\n", None),
            ("---\nname: ytrack\ndescription: a: b\n---\n", None),
            ("---\nname: ytrack\ndescription: [a]\n---\n", None),
            ("---\nname: ytrack\nmetadata: [a]\n---\n", None),
            (
                "---\nname: ytrack\nmetadata: {version: {a: b}}\n---\n",
                None,
            ),
            ("---\n- name\n---\n", None),
        ] {
            assert_eq!(read(text), want, "{text:?}");
        }
        assert_eq!(
            parse_meta(b"---\nname: ytrack\n---\n\xff").unwrap().name,
            NAME
        );
    }

    #[test]
    fn given_a_path_it_is_cleaned_by_its_text() {
        for (path, want) in [
            ("/a/./b//c/", "/a/b/c"),
            ("/a/b/../c", "/a/c"),
            ("/../a", "/a"),
            ("../a/../../b", "../../b"),
            ("a/..", "."),
        ] {
            assert_eq!(clean(Path::new(path)), Path::new(want), "{path}");
        }
    }
}
