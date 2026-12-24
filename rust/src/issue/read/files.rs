//! `ytrack issue attach`, `attachments` and `download`.

use std::fs::File;
use std::io::{Error, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Deserialize;

use super::super::model::{User, json_list, json_number, json_object, json_time, json_user};
use super::super::{not_found, on_issue, parse_ref};
use super::interrupt;
use super::upload::{check_files, extension, join, send_files};
use super::{ONE_ISSUE, issue_path, on_own_issue, pages, written};
use crate::config::{App, os_error};
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::Client;
use crate::output::{Style, Table, json_fields, json_str, print, rfc3339, sanitize, write_json};

/// A file on an issue or a comment. An upload answers with the first four attributes only.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    id: Option<String>,
    name: Option<String>,
    size: Option<i64>,
    mime_type: Option<String>,
    /// A signed path from the server's root.
    url: Option<String>,
    created: Option<i64>,
    author: Option<User>,
    comment: Option<Id>,
}

#[derive(Deserialize)]
struct Id {
    id: Option<String>,
}

/// The --json fields of a comment's attachment, sorted as they are written.
const OWN_FIELDS: [&str; 4] = ["id", "mimeType", "name", "size"];

impl Attachment {
    pub fn id(&self) -> &str {
        self.id.as_deref().unwrap_or_default()
    }

    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }

    /// The comment the file is on, "" for the issue itself.
    pub fn comment(&self) -> &str {
        let id = self.comment.as_ref().and_then(|c| c.id.as_deref());
        id.unwrap_or_default()
    }

    fn field(&self, out: &mut Vec<u8>, name: &str) {
        match name {
            "name" => json_str(out, self.name()),
            "id" => json_str(out, self.id()),
            "size" => json_number(out, self.size),
            "mimeType" => json_str(out, self.mime_type.as_deref().unwrap_or_default()),
            "created" => json_time(out, self.created),
            "author" => json_user(out, self.author.as_ref()),
            _ if self.comment().is_empty() => out.extend(b"null"),
            _ => json_str(out, self.comment()),
        }
    }

    pub fn export(&self, out: &mut Vec<u8>) {
        json_object(out, &OWN_FIELDS.map(String::from), |out, name| {
            self.field(out, name);
        });
    }
}

/// Every file of an issue, those on its comments included.
pub fn attachments_of(c: &Client, issue: &str) -> Result<Vec<Attachment>> {
    let path = format!(
        "{}/attachments?fields=id,name,size,mimeType,url,created,author(login,fullName),comment(id)",
        issue_path(issue)
    );
    pages(c, &path, 0, 0)
}

fn write_list(app: &App, p: &Parsed, names: &[String], list: &[Attachment]) -> Result<()> {
    let mut out = vec![];
    json_list(&mut out, list, |out, a| {
        json_object(out, names, |out, name| a.field(out, name));
    });
    out.push(b'\n');
    write_json(&app.io, p, &out)
}

pub fn attach(app: &App, p: &Parsed) -> Result<()> {
    let [issue, paths @ ..] = &p.args[..] else {
        return usage(NO_FILES);
    };
    if paths.is_empty() {
        return usage(NO_FILES);
    }
    let json = json_fields(p)?;
    let issue = parse_ref(issue)?;
    let files = check_files(paths)?;
    let created = on_own_issue(app, &issue, |c, host| {
        send_files(c, &issue_path(&issue.id), &files).map_err(|f| not_found(f, c, host, &issue.id))
    })?;
    if let Some(names) = json {
        return write_list(app, p, &names, &created);
    }
    let lines = created
        .iter()
        .map(|a| format!("{}\t{}\n", sanitize(a.name(), true), a.id()));
    print(lines.collect::<String>().as_bytes())
}

const NO_FILES: &str = "expected an issue ID or URL and at least one file, e.g. APP-123 log.txt";

pub fn attachments(app: &App, p: &Parsed) -> Result<()> {
    p.exact_args(1, ONE_ISSUE)?;
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let list = on_issue(app, &issue, false, |c, host| {
        attachments_of(c, &issue.id).map_err(|f| not_found(f, c, host, &issue.id))
    })?;
    if let Some(names) = json {
        return write_list(app, p, &names, &list);
    }
    if list.is_empty() {
        eprintln!("{} has no attachments", issue.id);
        return Ok(());
    }
    let headers = ["name", "id", "size", "type", "created", "author", "comment"];
    let mut t = Table::new(&app.io, &headers);
    for a in &list {
        t.cell(a.name(), Style::Bold);
        t.cell(a.id(), Style::Dim);
        t.cell(&a.size.unwrap_or(0).to_string(), Style::Plain);
        t.cell(a.mime_type.as_deref().unwrap_or_default(), Style::Dim);
        t.cell(&a.created.map(rfc3339).unwrap_or_default(), Style::Plain);
        t.cell(written(a.author.as_ref()), Style::Plain);
        t.cell(a.comment(), Style::Dim);
    }
    print(&t.render())
}

pub fn download(app: &App, p: &Parsed) -> Result<()> {
    let [issue, wanted @ ..] = &p.args[..] else {
        return usage("expected an issue ID or URL, e.g. APP-123");
    };
    let issue = parse_ref(issue)?;
    on_issue(app, &issue, false, |c, host| {
        let all = attachments_of(c, &issue.id).map_err(|f| not_found(f, c, host, &issue.id))?;
        let picked = pick(all, &issue.id, p.text("comment"), wanted)?;
        if picked.is_empty() {
            eprintln!("{} has no attachments", issue.id);
            return Ok(());
        }
        save_all(c, &picked, p.text("dir"), p.on("clobber"))
    })
}

/// The files of `comment`, if given, and among them those with a wanted name or ID, if any. One
/// that matches nothing is an error.
fn pick(
    mut all: Vec<Attachment>,
    issue: &str,
    comment: &str,
    wanted: &[String],
) -> Result<Vec<Attachment>> {
    let is = |a: &Attachment, w: &String| a.name() == w || a.id() == w;
    all.retain(|a| {
        (comment.is_empty() || a.comment() == comment)
            && (wanted.is_empty() || wanted.iter().any(|w| is(a, w)))
    });
    let missing: Vec<String> = wanted
        .iter()
        .filter(|w| !all.iter().any(|a| is(a, w)))
        .map(|w| quoted(w))
        .collect();
    let place = if comment.is_empty() {
        issue.to_string()
    } else {
        format!("comment {comment} on {issue}")
    };
    if !missing.is_empty() {
        return Err(Fault::Other(format!(
            "no attachment named or with ID {} on {place}; see `ytrack issue attachments {issue}`",
            missing.join(", ")
        )));
    }
    if all.is_empty() && !comment.is_empty() {
        return Err(Fault::Other(format!("{place} has no attachments")));
    }
    Ok(all)
}

/// The file being written, for the thread that removes it on Ctrl-C.
#[derive(Default)]
struct Current {
    /// Its name as shown, None between files.
    name: Option<String>,
    /// What to remove, once it exists.
    partial: Option<PathBuf>,
}

fn save_all(c: &Client, files: &[Attachment], dir: &str, clobber: bool) -> Result<()> {
    make_dirs(dir).map_err(Fault::Other)?;
    let current = Arc::new(Mutex::new(Current::default()));
    let seen = current.clone();
    interrupt::watch(move || {
        let now = seen.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(name) = &now.name else { return };
        if let Some(path) = &now.partial {
            let _ = std::fs::remove_file(path);
        }
        eprintln!("{name}: interrupted; the partial file was removed\ncancelled");
        // The lock is still held, so the download cannot finish or start a file meanwhile.
        std::process::exit(2);
    });
    let (mut used, mut failed) = (vec![], vec![]);
    for a in files {
        let (name, why) = file_name(a, &mut used);
        let shown = sanitize(&name, true);
        if !why.is_empty() {
            let own = quoted(&sanitize(a.name(), true));
            eprintln!("saving {own} as {}: {why}", quoted(&shown));
        }
        lock(&current).name = Some(shown.clone());
        let done = save(c, a, &join(dir, &name), clobber, &current);
        *lock(&current) = Current::default();
        match done {
            Ok(size) => print(format!("{shown}\t{size}\n").as_bytes())?,
            Err(why) => {
                eprintln!("{shown}: {why}");
                failed.push(shown);
            }
        }
    }
    if failed.is_empty() {
        return Ok(());
    }
    Err(Fault::Other(format!(
        "could not download {} of {} attachments: {}",
        failed.len(),
        files.len(),
        failed.join(", ")
    )))
}

fn lock(current: &Mutex<Current>) -> std::sync::MutexGuard<'_, Current> {
    current.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Creates a directory and its parents, with the errors of Go's os.MkdirAll.
fn make_dirs(path: &str) -> std::result::Result<(), String> {
    let failed = |e: &Error| format!("mkdir {path}: {}", os_error(e));
    if let Ok(found) = std::fs::metadata(path) {
        return if found.is_dir() {
            Ok(())
        } else {
            // Go's ENOTDIR, which on Windows is "path not found".
            let code = if cfg!(windows) { 3 } else { 20 };
            Err(failed(&Error::from_raw_os_error(code)))
        };
    }
    let separator = |c| c == '/' || cfg!(windows) && c == '\\';
    let whole = path.trim_end_matches(separator);
    let parent = &whole[..whole.rfind(separator).unwrap_or(0)];
    if !parent.is_empty() {
        make_dirs(parent)?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o750);
    match builder.create(path) {
        Err(e) if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) => Err(failed(&e)),
        _ => Ok(()),
    }
}

/// A new file that only this user can read: an attachment can hold anything.
fn create(path: &str) -> std::io::Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Downloads a file to `path`. Without `clobber` the file must not exist; with it the download goes
/// to a temporary file that then takes its place, so a failure leaves the old one.
fn save(
    c: &Client,
    a: &Attachment,
    path: &str,
    clobber: bool,
    current: &Mutex<Current>,
) -> std::result::Result<u64, String> {
    let failed = |step: &str, at: &str, e: &Error| format!("{step} {at}: {}", os_error(e));
    let (file, at) = {
        let mut now = lock(current);
        let made = if clobber {
            temporary(path)
        } else {
            create(path).map(|f| (f, path.to_string())).map_err(|e| {
                if e.kind() == ErrorKind::AlreadyExists {
                    format!("{path} already exists; pass --clobber to overwrite it")
                } else {
                    failed("open", path, &e)
                }
            })
        }?;
        now.partial = Some(made.1.clone().into());
        made
    };
    let mut to = Named {
        file,
        path: at.clone(),
    };
    let done = match a.url.as_deref().unwrap_or_default() {
        "" => Err(format!("YouTrack gave no download URL for {}", a.id())),
        url => c.download(url, &mut to).map_err(|f| f.message().into()),
    };
    // Windows renames and removes only closed files.
    drop(to);
    let mut now = lock(current);
    let done = done.and_then(|size| {
        if clobber {
            std::fs::rename(&at, path)
                .map_err(|e| format!("rename {at} {path}: {}", os_error(&e)))?;
        }
        Ok(size)
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&at);
    }
    now.partial = None;
    done
}

/// A new file next to `path`.
fn temporary(path: &str) -> std::result::Result<(File, String), String> {
    let dir = Path::new(path).parent().unwrap_or(Path::new(""));
    let dir = dir.to_string_lossy();
    let mut seed = std::process::id();
    loop {
        let at = join(&dir, &format!(".ytrack-download-{seed}"));
        match create(&at) {
            Ok(file) => return Ok((file, at)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => seed = seed.wrapping_add(1),
            Err(e) => return Err(format!("open {at}: {}", os_error(&e))),
        }
    }
}

/// A file whose errors name it.
struct Named {
    file: File,
    path: String,
}

impl Write for Named {
    fn write(&mut self, part: &[u8]) -> std::io::Result<usize> {
        self.file.write(part).map_err(|e| {
            if e.kind() == ErrorKind::Interrupted {
                return e;
            }
            Error::other(format!("write {}: {}", self.path, os_error(&e)))
        })
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// The name to save a file under and why it is not its own, "" when it is. `used` has the names
/// taken so far in lower case, since some file systems ignore case.
fn file_name(a: &Attachment, used: &mut Vec<String>) -> (String, &'static str) {
    let own = a.name();
    let mut name = safe_name(own);
    let mut why = if name == own {
        ""
    } else if own.contains(['/', '\\']) {
        "attachment names cannot hold a path"
    } else {
        "the name is not a valid file name on every system"
    };
    if used.contains(&name.to_lowercase()) {
        let ext = extension(&name);
        let stem = &name[..name.len() - ext.len()];
        name = format!("{stem}-{}{ext}", safe_name(a.id()));
        why = "another attachment has the same name";
    }
    used.push(name.to_lowercase());
    (name, why)
}

/// Makes a name a plain file name on every system, so the file lands in the chosen directory under
/// it: "_" replaces separators, what Windows refuses, control characters and the dots and spaces at
/// the end, and precedes the name of a Windows device.
fn safe_name(name: &str) -> String {
    let replace = |c| match c {
        '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*' | '\0'..='\x1F' | '\x7F' => '_',
        c => c,
    };
    let mapped: String = name.chars().map(replace).collect();
    let kept = mapped.trim_end_matches(['.', ' ']);
    let mut out = format!("{kept}{}", "_".repeat(mapped.len() - kept.len()));
    if out.is_empty() {
        out.push('_');
    }
    if is_device(&out) {
        out.insert(0, '_');
    }
    out
}

/// Whether Windows reads a name as a device, with any extension and in any case.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end_matches(' ').to_ascii_uppercase();
    let numbered = |s: &str| {
        let mut rest = s.chars();
        matches!(rest.next(), Some('0'..='9' | '¹' | '²' | '³')) && rest.next().is_none()
    };
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"]
        .iter()
        .any(|d| stem.strip_prefix(d).is_some_and(numbered))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_any_attachment_name_it_makes_a_plain_file_name() {
        for (name, want) in [
            ("trace.log", "trace.log"),
            ("../evil.txt", ".._evil.txt"),
            (r"C:\x", "C__x"),
            ("a. ", "a__"),
            ("report.", "report_"),
            (".", "_"),
            ("..", "__"),
            ("", "_"),
            ("NUL.txt", "_NUL.txt"),
            ("nul", "_nul"),
            ("Com1.tar.gz", "_Com1.tar.gz"),
            ("lpt9", "_lpt9"),
            ("COM¹.log", "_COM¹.log"),
            ("CON .txt", "_CON .txt"),
            ("conin$", "_conin$"),
            ("NULL.txt", "NULL.txt"),
            ("com10", "com10"),
            ("nul.", "nul_"),
            ("a<b>c\"d|e?f*g", "a_b_c_d_e_f_g"),
            ("tab\there", "tab_here"),
        ] {
            assert_eq!(safe_name(name), want, "{name:?}");
        }
    }
}
