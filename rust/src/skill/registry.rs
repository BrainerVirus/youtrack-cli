//! The list of skills directories that hold a copy ytrack installed or adopted. The Go build reads
//! and writes the same file.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use saphyr::{LoadableYamlNode, MarkedYaml, Scalar, YamlData};

use super::copy::{
    ENTRY, NAME, Taken, Trouble, absolute, clean, entries, follow, install, parse_meta, resolve,
    scalar, try_lock,
};
use crate::config::{env, os_error, write_file_atomic};
use crate::upgrade::version::{is_release, newer};

const HEADER: &str = "# The skills directories ytrack installed its agent skill into. Managed by
# ytrack skill install, uninstall and sync; see ytrack skill list.
";

/// The home-level skills directories of the agents ytrack knows. ~/.agents/skills is first, as
/// `npx skills add` keeps its copy there and links the others to it. The first two are where
/// `ytrack skill install` writes without --dir.
const HOME_DIRS: [&str; 8] = [
    ".agents/skills",
    ".claude/skills",
    ".codex/skills",
    ".cursor/skills",
    ".config/opencode/skills",
    ".pi/agent/skills",
    ".grok/skills",
    ".copilot/skills",
];

/// The user's home directory, or why it is not known.
pub fn home() -> Result<PathBuf, String> {
    let (name, missing) = if cfg!(windows) {
        ("USERPROFILE", "%userprofile% is not defined")
    } else {
        ("HOME", "$HOME is not defined")
    };
    match env(name) {
        dir if dir.is_empty() => Err(missing.into()),
        dir => Ok(dir.into()),
    }
}

fn state_dir() -> Result<PathBuf, String> {
    let mut names = vec!["XDG_STATE_HOME"];
    if cfg!(windows) {
        names.push("LocalAppData");
    }
    if let Some(dir) = names.into_iter().map(env).find(|d| !d.is_empty()) {
        return Ok(Path::new(&dir).join("ytrack"));
    }
    home()
        .map(|h| h.join(".local").join("state").join("ytrack"))
        .map_err(|e| format!("cannot locate the state directory: {e}"))
}

/// Where the copies and the registry are. A value rather than the environment, so tests never see
/// the user's own.
pub struct Places {
    pub home: PathBuf,
    pub state: PathBuf,
}

impl Places {
    pub fn from_env() -> Result<Places, String> {
        Ok(Places {
            state: state_dir()?,
            home: home()?,
        })
    }

    pub fn home_dirs(&self) -> impl Iterator<Item = PathBuf> {
        HOME_DIRS.iter().map(|rel| clean(&self.home.join(rel)))
    }

    pub fn default_dirs(&self) -> Vec<PathBuf> {
        self.home_dirs().take(2).collect()
    }

    fn registry(&self) -> PathBuf {
        self.state.join("skills.yml")
    }

    /// Held while a process syncs copies or changes the registry.
    pub fn lock(&self) -> PathBuf {
        self.state.join("skills.lock")
    }

    /// Whether ytrack keeps the copy in `dir` at its own version: a home-level skills directory,
    /// or one under the home directory and outside any git work tree. A copy in a repository is
    /// the repository's.
    fn manages(&self, dir: &Path) -> bool {
        let dir = clean(dir);
        self.home_dirs().any(|d| d == dir)
            || (dir.starts_with(clean(&self.home))
                && !dir
                    .ancestors()
                    .any(|d| std::fs::symlink_metadata(d.join(".git")).is_ok()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Current,
    Stale,
    Newer,
    /// Deleted, or replaced by something that is not the ytrack skill.
    Missing,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Current => "current",
            State::Stale => "stale",
            State::Newer => "newer",
            State::Missing => "missing",
        }
    }
}

/// A recorded copy as found on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct Copy {
    pub dir: PathBuf,
    pub path: PathBuf,
    /// metadata.version of its SKILL.md; empty when missing.
    pub version: String,
    pub state: State,
    pub managed: bool,
}

impl Copy {
    fn inspect(places: &Places, dir: &Path, version: &str) -> Copy {
        let path = clean(&dir.join(NAME));
        let found = match resolve(&path) {
            Ok((target, true)) => std::fs::read(target.join(ENTRY)).ok(),
            _ => None,
        };
        let meta = found.and_then(|b| parse_meta(&b));
        let state = match &meta {
            None => State::Missing,
            Some(m) if m.version == version => State::Current,
            Some(m) if newer(&m.version, version) => State::Newer,
            Some(_) => State::Stale,
        };
        Copy {
            dir: dir.into(),
            path,
            version: meta.unwrap_or_default().version,
            state,
            managed: places.manages(dir),
        }
    }
}

/// What a sync did with one recorded copy.
#[derive(Debug, PartialEq)]
pub enum Action {
    Updated,
    /// The copy is gone or something else is there: forgotten, never re-created.
    Dropped,
    /// In a repository: left as it is.
    Manual,
    /// A newer ytrack's: left as it is.
    Kept,
    /// Still recorded.
    Failed(Trouble),
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Action::Updated => "updated",
            Action::Dropped => "dropped",
            Action::Manual => "manual",
            Action::Kept => "kept",
            Action::Failed(_) => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Listed {
    /// The version every managed copy was last brought to.
    pub synced: String,
    pub dirs: Vec<PathBuf>,
}

pub struct Registry<'a> {
    places: &'a Places,
    pub listed: Listed,
    /// Whether it lists copies its file does not.
    pub adopted: bool,
}

/// Identifies the copy in `<dir>/ytrack`: its real path, and whether it is reached by a symlink.
fn copy_id(dir: &Path) -> (PathBuf, bool) {
    let path = dir.join(NAME);
    let link = std::fs::symlink_metadata(&path).is_ok_and(|i| i.is_symlink());
    (follow(&path).unwrap_or_else(|_| clean(&path)), link)
}

fn read(text: &str) -> Option<Listed> {
    let docs = MarkedYaml::load_from_str(text).ok()?;
    let mut listed = Listed::default();
    let Some(doc) = docs.first() else {
        return Some(listed);
    };
    for (key, value) in entries(text, doc)? {
        match (key.as_str(), &value.data) {
            ("synced", _) => listed.synced = scalar(text, value)?,
            ("dirs", YamlData::Value(Scalar::Null)) => {}
            ("dirs", YamlData::Sequence(items)) => {
                for item in items {
                    if !matches!(item.data, YamlData::Value(Scalar::Null)) {
                        listed.dirs.push(scalar(text, item)?.into());
                    }
                }
            }
            ("dirs", _) => return None,
            _ => {}
        }
    }
    Some(listed)
}

/// A path or a version as yaml.v3 writes it: plain when that reads back as the same string.
fn yaml_string(s: &str) -> String {
    let odd = |c: char| {
        c.is_control() || c as u32 > 0xffff || matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}')
    };
    // Paths and versions never read as another type, except a hand-written number such as 1.5.
    if s.is_empty() || s.contains(odd) || s.parse::<f64>().is_ok() {
        let mut out = String::from("\"");
        for c in s.chars() {
            match c {
                '"' | '\\' => out.extend(['\\', c]),
                '\t' => out.push_str("\\t"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                c if !odd(c) => out.push(c),
                c if (c as u32) < 0x100 => out.push_str(&format!("\\x{:02X}", c as u32)),
                c if (c as u32) < 0x1_0000 => out.push_str(&format!("\\u{:04X}", c as u32)),
                c => out.push_str(&format!("\\U{:08X}", c as u32)),
            }
        }
        return out + "\"";
    }
    let quote = s.contains(": ")
        || s.contains(" #")
        || s.ends_with([':', ' '])
        || s.starts_with(|c: char| " #,[]{}&*!|>'\"%@`".contains(c));
    if quote {
        return format!("'{}'", s.replace('\'', "''"));
    }
    s.into()
}

fn write(listed: &Listed) -> String {
    let mut out = String::from(HEADER);
    if !listed.synced.is_empty() {
        out += &format!("synced: {}\n", yaml_string(&listed.synced));
    }
    if listed.dirs.is_empty() {
        return out + "dirs: []\n";
    }
    out += "dirs:\n";
    for dir in &listed.dirs {
        out += &format!("    - {}\n", yaml_string(&dir.to_string_lossy()));
    }
    out
}

impl<'a> Registry<'a> {
    /// Reads the registry and adopts every home-level directory that holds the ytrack skill and is
    /// not listed: a copy from before the registry existed, or from another tool such as `npx
    /// skills add`. Without a file yet, `synced` becomes the newest version among them, so an older
    /// ytrack never rewrites them.
    pub fn open(places: &'a Places) -> Result<Registry<'a>, String> {
        let path = places.registry();
        let file = match std::fs::read_to_string(&path) {
            Ok(text) => {
                let listed = read(&text);
                Some(listed.ok_or(format!("reading {}: not a list of skills", path.display()))?)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(format!("open {}: {}", path.display(), os_error(&e))),
        };
        let fresh = file.is_none();
        let mut r = Registry {
            places,
            listed: file.unwrap_or_default(),
            adopted: false,
        };
        for dir in places.home_dirs() {
            if matches!(resolve(&dir.join(NAME)), Ok((_, true))) && r.record(&dir) {
                r.adopted = true;
            }
        }
        if fresh {
            for c in r.copies("") {
                let synced = &r.listed.synced;
                if is_release(&c.version) && (synced.is_empty() || newer(&c.version, synced)) {
                    r.listed.synced = c.version;
                }
            }
        }
        Ok(r)
    }

    pub fn save(&mut self) -> Result<(), String> {
        let path = self.places.registry();
        write_file_atomic(&path, write(&self.listed).as_bytes())
            .map_err(|e| format!("open {}: {}", path.display(), os_error(&e)))?;
        self.adopted = false;
        Ok(())
    }

    /// Adds a directory and says whether the list changed. One copy symlinked into several
    /// directories is listed once, by the directory that holds it rather than by a link.
    pub fn record(&mut self, dir: &Path) -> bool {
        let Ok(dir) = absolute(dir) else { return false };
        let mut own = None;
        for listed in &mut self.listed.dirs {
            if *listed == dir {
                return false;
            }
            let (id, link) = own.get_or_insert_with(|| copy_id(&dir));
            let (other, other_link) = copy_id(listed);
            if other == *id {
                let better = other_link && !*link;
                if better {
                    *listed = dir;
                }
                return better;
            }
        }
        self.listed.dirs.push(dir);
        true
    }

    /// Removes a directory and says whether it was listed.
    pub fn forget(&mut self, dir: &Path) -> bool {
        let before = self.listed.dirs.len();
        self.listed.dirs.retain(|d| d != dir);
        self.listed.dirs.len() < before
    }

    pub fn copies(&self, version: &str) -> Vec<Copy> {
        let dirs = self.listed.dirs.iter();
        dirs.map(|d| Copy::inspect(self.places, d, version))
            .collect()
    }

    /// Brings every managed copy to `version` and says what it did with each. A copy from a newer
    /// ytrack is kept, unless `force`. `synced` becomes `version` only when nothing failed, and is
    /// lowered only by `force`.
    pub fn sync(&mut self, version: &str, force: bool, wait: bool) -> Vec<(Copy, Action)> {
        let mut results = vec![];
        let mut done: Vec<PathBuf> = vec![];
        for mut c in self.copies(version) {
            let action = if c.state == State::Missing {
                Action::Dropped
            } else if !c.managed {
                Action::Manual
            } else if c.state == State::Newer && !force {
                Action::Kept
            } else {
                let (id, _) = copy_id(&c.dir);
                let written = if done.contains(&id) {
                    Ok(())
                } else {
                    install(&c.dir, version, wait).map(|_| done.push(id))
                };
                match written {
                    Ok(()) => {
                        c.version = version.into();
                        c.state = State::Current;
                        Action::Updated
                    }
                    Err(e) => Action::Failed(e),
                }
            };
            results.push((c, action));
        }
        self.listed.dirs = results
            .iter()
            .filter(|(_, a)| *a != Action::Dropped)
            .map(|(c, _)| c.dir.clone())
            .collect();
        let failed = results.iter().any(|(_, a)| matches!(a, Action::Failed(_)));
        if !failed && (force || !newer(&self.listed.synced, version)) {
            self.listed.synced = version.into();
        }
        results
    }

    /// Whether `version` should rewrite the copies: it is a release, no managed copy is newer, and
    /// either one is older or the last sync was by an older ytrack.
    fn sync_due(&self, version: &str) -> bool {
        let synced = &self.listed.synced;
        let stamped = is_release(synced);
        if self.listed.dirs.is_empty()
            || !is_release(version)
            || (stamped && newer(synced, version))
        {
            return false;
        }
        let mut older = stamped && newer(version, synced);
        for c in self.copies(version) {
            if !c.managed || c.state == State::Missing {
                continue;
            }
            if c.state == State::Newer {
                return false;
            }
            older |= c.state == State::Stale;
        }
        older
    }
}

/// Keeps the installed copies at the running version, so an upgrade never leaves an older skill
/// behind. Silent and best-effort: it never waits for another ytrack, and nothing it fails to read
/// or write changes the command's outcome.
pub fn refresh(places: &Places, version: &str) {
    let due = |r: &Registry| r.adopted || r.sync_due(version);
    if !Registry::open(places).is_ok_and(|r| due(&r)) {
        return;
    }
    let Taken::Held(_lock) = try_lock(&places.lock()) else {
        return;
    };
    // Another ytrack may have changed the registry before the lock was taken.
    let Ok(mut r) = Registry::open(places) else {
        return;
    };
    if r.adopted {
        let _ = r.save();
    }
    if !r.sync_due(version) {
        return;
    }
    let before = r.listed.clone();
    r.sync(version, false, false);
    if r.listed != before {
        let _ = r.save();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// A home directory of its own, removed when dropped.
    struct Home(Places);

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0.home);
        }
    }

    impl Home {
        fn new() -> Home {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let home =
                std::env::temp_dir().join(format!("ytrack-skill-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&home).unwrap();
            let home = std::fs::canonicalize(home).unwrap();
            Home(Places {
                state: home.join("state"),
                home,
            })
        }

        fn dir(&self, rel: &str) -> PathBuf {
            self.0.home.join(rel)
        }

        /// Installs `version` into each directory and records them, as `ytrack skill install`.
        fn install(&self, version: &str, dirs: &[&str]) {
            for dir in dirs {
                install(&self.dir(dir), version, true).unwrap();
            }
            let mut r = Registry::open(&self.0).unwrap();
            for dir in dirs {
                r.record(&self.dir(dir));
            }
            r.listed.synced = version.into();
            r.save().unwrap();
        }

        fn version(&self, dir: &str) -> String {
            Copy::inspect(&self.0, &self.dir(dir), "").version
        }

        fn listed(&self) -> Listed {
            read(&std::fs::read_to_string(self.0.registry()).unwrap()).unwrap()
        }
    }

    const AGENTS: &str = ".agents/skills";
    const CLAUDE: &str = ".claude/skills";

    #[test]
    fn given_a_newer_release_the_refresh_updates_the_home_copies_only() {
        let home = Home::new();
        std::fs::create_dir_all(home.dir("repo/.git")).unwrap();
        home.install("1.0.0", &[AGENTS, CLAUDE, "repo/skills", "other/skills"]);
        std::fs::remove_dir_all(home.dir(CLAUDE).join(NAME)).unwrap();
        refresh(&home.0, "1.1.0");
        assert_eq!(home.version(AGENTS), "1.1.0");
        assert_eq!(home.version("other/skills"), "1.1.0");
        assert_eq!(home.version("repo/skills"), "1.0.0");
        assert!(!home.dir(CLAUDE).join(NAME).exists());
        let dirs = [AGENTS, "repo/skills", "other/skills"].map(|d| home.dir(d));
        assert_eq!(
            home.listed(),
            Listed {
                synced: "1.1.0".into(),
                dirs: dirs.into()
            }
        );
        assert!(!home.0.lock().exists());
    }

    #[test]
    fn given_an_older_or_development_build_the_refresh_changes_nothing() {
        for version in ["1.0.0", "1.2.0-3-gabc1234", "dev"] {
            let home = Home::new();
            home.install("1.1.0", &[AGENTS]);
            refresh(&home.0, version);
            assert_eq!(home.version(AGENTS), "1.1.0", "{version}");
            assert_eq!(home.listed().synced, "1.1.0", "{version}");
        }
    }

    #[test]
    fn given_a_copy_ytrack_did_not_list_the_refresh_adopts_it_and_nothing_foreign() {
        let home = Home::new();
        install(&home.dir(AGENTS), "1.0.0", true).unwrap();
        let foreign = home.dir(CLAUDE).join(NAME);
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(foreign.join(ENTRY), "---\nname: mine\n---\n").unwrap();
        refresh(&home.0, "dev");
        let adopted = Listed {
            synced: "1.0.0".into(),
            dirs: vec![home.dir(AGENTS)],
        };
        assert_eq!(home.listed(), adopted);
        assert_eq!(
            install(&home.dir(CLAUDE), "1.0.0", true),
            Err(Trouble::Foreign(foreign))
        );
    }

    #[test]
    fn given_another_ytrack_at_work_the_refresh_leaves_at_once() {
        let home = Home::new();
        home.install("1.0.0", &[AGENTS]);
        let Taken::Held(lock) = try_lock(&home.0.lock()) else {
            panic!("the lock is free")
        };
        refresh(&home.0, "1.1.0");
        assert_eq!(home.version(AGENTS), "1.0.0");
        drop(lock);

        // A copy being installed is skipped, and the next run tries again.
        let busy = home.dir(AGENTS).join(".ytrack-install.lock");
        std::fs::write(&busy, "1").unwrap();
        refresh(&home.0, "1.1.0");
        assert_eq!(home.version(AGENTS), "1.0.0");
        assert_eq!(home.listed().synced, "1.0.0");
        std::fs::remove_file(&busy).unwrap();
        refresh(&home.0, "1.1.0");
        assert_eq!(home.version(AGENTS), "1.1.0");
    }

    #[test]
    fn given_a_lock_a_killed_process_left_it_is_taken_over() {
        let home = Home::new();
        home.install("1.0.0", &[AGENTS]);
        let lock = home.0.lock();
        std::fs::write(&lock, "1").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(61);
        let file = std::fs::File::options().write(true).open(&lock).unwrap();
        file.set_modified(old).unwrap();
        refresh(&home.0, "1.1.0");
        assert_eq!(home.version(AGENTS), "1.1.0");
        assert!(!lock.exists());
    }

    #[test]
    fn given_odd_paths_the_registry_reads_back_the_same() {
        let listed = Listed {
            synced: "1.5".into(),
            dirs: [
                "/a b/c",
                "/x: y",
                "/a #b",
                "/end:",
                "/q'\"",
                "/\t\u{1f600}\u{1}",
                "C:\\x",
                "",
            ]
            .map(PathBuf::from)
            .into(),
        };
        let text = write(&listed);
        assert_eq!(read(&text), Some(listed));
        assert!(text.contains("\nsynced: \"1.5\"\ndirs:\n    - /a b/c\n    - '/x: y'\n"));
        assert_eq!(read(HEADER), Some(Listed::default()));
        assert!(write(&Listed::default()).ends_with("\ndirs: []\n"));
        assert_eq!(read("dirs: x"), None);
    }

    /// The refresh runs before every command. Prints the cost; it asserts nothing about time.
    #[test]
    #[ignore = "a measurement"]
    fn given_two_current_copies_how_long_the_refresh_takes() {
        let home = Home::new();
        home.install("1.0.0", &[AGENTS, CLAUDE]);
        let started = std::time::Instant::now();
        for _ in 0..1000 {
            refresh(&home.0, "1.0.0");
        }
        println!("{:?} per run", started.elapsed() / 1000);
    }
}
