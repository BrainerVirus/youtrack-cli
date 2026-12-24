//! Text written by the user: from a flag, a file, standard input or their editor.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::config::{App, env, os_error, read_file};
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::interrupt;

fn other<T>(msg: String) -> Result<T> {
    Err(Fault::Other(msg))
}

/// $YTRACK_EDITOR, $GIT_EDITOR, $VISUAL or $EDITOR, else the platform's.
pub fn command() -> String {
    let names = ["YTRACK_EDITOR", "GIT_EDITOR", "VISUAL", "EDITOR"];
    let set = names.into_iter().map(env).find(|v| !v.is_empty());
    set.unwrap_or_else(|| if cfg!(windows) { "notepad" } else { "vi" }.into())
}

/// Splits a command line as a POSIX shell does, comments included, without expanding anything.
fn split(line: &str) -> Option<Vec<String>> {
    let (mut words, mut word, mut quote) = (vec![], None::<String>, None);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None | Some('"'), '\\') => word.get_or_insert_default().push(chars.next()?),
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, ' ' | '\t' | '\r' | '\n') => words.extend(word.take()),
            (None, '#') if word.is_none() => {
                chars.by_ref().find(|c| *c == '\n');
            }
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

/// Creates a file only this user can read, named prefix, something unused, suffix.
pub fn temp_file(prefix: &str, suffix: &str, text: &str) -> std::io::Result<PathBuf> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut seed = u128::from(std::process::id());
    loop {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        seed = seed.wrapping_mul(31) ^ now.map_or(0, |d| d.as_nanos());
        let name = format!("{prefix}{}{suffix}", seed % 10_000_000_000);
        let path = std::env::temp_dir().join(name);
        match options.open(&path) {
            Ok(mut f) => {
                let written = f.write_all(text.as_bytes());
                drop(f);
                if written.is_err() {
                    let _ = std::fs::remove_file(&path);
                }
                return written.map(|()| path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// Whether Ctrl-C ended the editor. Then the user cancelled, whether or not ytrack has seen its own
/// signal by now. A shell script reports 130 for a program in it.
fn ended_by_ctrl_c(status: ExitStatus) -> bool {
    #[cfg(unix)]
    if std::os::unix::process::ExitStatusExt::signal(&status) == Some(2) {
        return true;
    }
    // STATUS_CONTROL_C_EXIT
    let code = if cfg!(windows) {
        0xC000_013A_u32 as i32
    } else {
        130
    };
    status.code() == Some(code)
}

fn run(command: &str, path: &Path) -> Result<()> {
    // An existing file is taken whole, so a path with spaces needs no quotes.
    let words = if Path::new(command).is_file() {
        Some(vec![command.to_string()])
    } else {
        split(command)
    };
    let Some((program, args)) = words.as_deref().and_then(<[String]>::split_first) else {
        return other(format!("invalid editor command {}", quoted(command)));
    };
    let name = quoted(program);
    let done = Command::new(program)
        .args(args)
        .arg(path)
        .stdout(Stdio::from(std::io::stderr()))
        .status();
    match done {
        Ok(s) if s.success() => Ok(()),
        Ok(s) if ended_by_ctrl_c(s) => Err(Fault::Cancelled),
        Ok(s) => {
            let code = s.code().unwrap_or(-1);
            other(format!("editor {name} exited with status {code}"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !program.contains('/') => other(
            format!("running editor {name}: exec: {name}: executable file not found in $PATH"),
        ),
        Err(e) => other(format!(
            "running editor {name}: fork/exec {program}: {}",
            os_error(&e)
        )),
    }
}

/// The editor's file, when it holds text that is not sent yet: from `Source::read` to
/// `Draft::keep`.
static EDITED: Mutex<Option<PathBuf>> = Mutex::new(None);

fn edited() -> MutexGuard<'static, Option<PathBuf>> {
    EDITED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Without the blanks at the end that editors add.
fn trimmed(text: &str) -> &str {
    text.trim_end_matches([' ', '\t', '\r', '\n'])
}

/// Whether a user would miss `text`, written over `initial`.
fn worth_keeping(text: &str, initial: &str) -> bool {
    !text.trim().is_empty() && trimmed(text) != trimmed(initial)
}

fn note(undone: &str, path: &Path) -> String {
    format!("! {undone}; your text is saved in {}\n", path.display())
}

/// The text after the user edited `initial`, without blanks at its end. The editor writes to
/// stderr, so stdout stays clean. Its file stays, and is in `EDITED`, when it is worth keeping;
/// if the editor fails, a line that starts with `undone` says where it is.
fn edit(command: &str, undone: &str, initial: &str) -> Result<String> {
    let path = temp_file("ytrack-", ".md", initial).map_err(|e| Fault::Other(os_error(&e)))?;
    let done = run(command, &path);
    let text = std::fs::read(&path).map(|b| String::from_utf8_lossy(&b).into_owned());
    let keep = match &text {
        Ok(t) => worth_keeping(t, initial),
        Err(_) => path.exists(),
    };
    let text = done.and_then(|()| text.map_err(|e| Fault::Other(os_error(&e))));
    match &text {
        _ if !keep => {
            let _ = std::fs::remove_file(&path);
        }
        Ok(_) => *edited() = Some(path),
        Err(_) => eprint!("{}", note(undone, &path)),
    }
    text.map(|t| trimmed(&t).into())
}

/// Where a text comes from: `--<name>`, `--<name>-file` or `--editor`.
pub struct Source {
    what: &'static str,
    /// What did not happen when the text from the editor is not sent; "" for a comment, where it
    /// depends on whether there is one already.
    undone: &'static str,
    text: Option<String>,
    file: String,
    pub editor: bool,
}

impl Source {
    /// --body, --body-file and --editor. Without any, the editor when the user can be asked.
    pub fn body(app: &App, p: &Parsed) -> Result<Source> {
        let mut s = Source::from_flags(p, "body", "comment", "")?;
        if !s.given() {
            if !app.io.can_prompt() {
                return usage(
                    "`--body`, `--body-file` or `--editor` required when not running interactively",
                );
            }
            s.editor = true;
        }
        Ok(s)
    }

    /// --description, --description-file and --editor, of which none has to be given. `undone` is
    /// for `Draft::keep`.
    pub fn description(app: &App, p: &Parsed, undone: &'static str) -> Result<Source> {
        let s = Source::from_flags(p, "description", "description", undone)?;
        if s.editor && !app.io.can_prompt() {
            return usage(
                "`--editor` needs a terminal; use `--description` or `--description-file` instead",
            );
        }
        Ok(s)
    }

    fn from_flags(
        p: &Parsed,
        name: &str,
        what: &'static str,
        undone: &'static str,
    ) -> Result<Source> {
        let s = Source {
            what,
            undone,
            text: p.changed(name).then(|| p.text(name).into()),
            file: p.text(&format!("{name}-file")).into(),
            editor: p.on("editor"),
        };
        let given = [s.text.is_some(), !s.file.is_empty(), s.editor];
        if given.into_iter().filter(|g| *g).count() > 1 {
            return usage(format!(
                "specify only one of `--{name}`, `--{name}-file` or `--editor`"
            ));
        }
        Ok(s)
    }

    pub fn given(&self) -> bool {
        self.text.is_some() || !self.file.is_empty() || self.editor
    }

    /// The text; the editor starts with `initial`, and what it leaves loses trailing blanks. A
    /// signal waits for the editor to end. The text is then still to be kept with `Draft::keep`.
    pub fn read(&self, initial: &str) -> Result<String> {
        if self.editor {
            interrupt::hold();
            let undone = match self.undone {
                "" if initial.is_empty() => "the comment was not posted",
                "" => "the comment was not changed",
                undone => undone,
            };
            let text = edit(&command(), undone, initial);
            // `Draft::keep` goes on from here. An unchanged comment is not sent, so there is
            // nothing to cancel.
            let unchanged = self.what == "comment" && !initial.trim().is_empty();
            if edited().is_some() || unchanged && text.as_ref().is_ok_and(|t| t == initial) {
                return text;
            }
            return if interrupt::release() {
                Err(Fault::Cancelled)
            } else {
                text
            };
        }
        let mut bytes = vec![];
        match self.file.as_str() {
            "" => return Ok(self.text.clone().unwrap_or_default()),
            "-" => {
                if let Err(e) = std::io::stdin().read_to_end(&mut bytes) {
                    return other(format!("reading standard input: {}", os_error(&e)));
                }
            }
            file => {
                bytes = read_file(file).map_err(|why| {
                    Fault::Other(format!("reading the {} file: {why}", self.what))
                })?;
            }
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// Text the user wrote, in a file until it is sent, so that no failure or signal loses it. The file
/// goes when this is dropped, unless `tell` was called.
pub struct Draft {
    path: PathBuf,
    note: String,
    guard: Option<interrupt::Guard>,
}

impl Draft {
    /// Keeps `text`, which `Source::read` got from the editor, in the editor's file; None when the
    /// user changed nothing. `undone` says what did not happen if it is not sent, such as "the
    /// comment was not posted". Ends the command here when a signal came while the text was
    /// written.
    pub fn keep(undone: &str, text: &str) -> Option<Draft> {
        let path = edited().take();
        // Written again should something have cleaned it up.
        let path = path.filter(|p| p.exists() || std::fs::write(p, text).is_ok());
        let draft = path.map(|path| Draft::new(undone, path));
        if interrupt::release() {
            if let Some(draft) = draft {
                draft.tell();
            }
            eprintln!("cancelled");
            std::process::exit(2);
        }
        draft
    }

    /// Keeps `text`, which was typed at a question, in a file whose name starts with `prefix`.
    pub fn write(undone: &str, prefix: &str, text: &str) -> Option<Draft> {
        let path = temp_file(prefix, ".md", text).ok()?;
        Some(Draft::new(undone, path))
    }

    fn new(undone: &str, path: PathBuf) -> Draft {
        let note = note(undone, &path);
        let guard = Some(interrupt::on_cancel(None, &note));
        Draft { path, note, guard }
    }

    /// Adds to the text in the file.
    pub fn add(&self, text: &str) {
        let file = std::fs::OpenOptions::new().append(true).open(&self.path);
        let _ = file.and_then(|mut f| f.write_all(text.as_bytes()));
    }

    /// Says where the text is and leaves it there.
    pub fn tell(mut self) {
        eprint!("{}", self.note);
        self.path = PathBuf::new();
    }

    /// What became of sending the text in `draft`: tells where it is if that failed.
    pub fn settle<T>(draft: Option<Draft>, done: Result<T>) -> Result<T> {
        if done.is_err()
            && let Some(draft) = draft
        {
            draft.tell();
        }
        done
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        // First, so that a signal does not name a file that is gone.
        self.guard = None;
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_an_editor_command_it_is_split_like_a_shell_would() {
        let ok = |line: &str, want: &[&str]| assert_eq!(split(line).unwrap(), want, "{line}");
        ok("code --wait", &["code", "--wait"]);
        ok(
            r#""/a b/vim" -c 'set tw=72'"#,
            &["/a b/vim", "-c", "set tw=72"],
        );
        ok(r"/a\ b/vim x\#y a#b # rest", &["/a b/vim", "x#y", "a#b"]);
        ok("'' x", &["", "x"]);
        for bad in ["'open", "\"open", "x\\"] {
            assert!(split(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn given_a_text_it_is_worth_keeping_when_the_user_wrote_something() {
        assert!(worth_keeping("new", "") && worth_keeping("old and new\n", "old"));
        assert!(!worth_keeping(" \n\t", "") && !worth_keeping("", "old"));
        assert!(!worth_keeping("old\r\n", "old") && !worth_keeping("old", "old \n"));
    }

    /// One test, because a process has one editor's file and one line to say on a signal.
    #[test]
    fn given_a_draft_its_file_stays_only_when_the_text_was_not_sent() {
        let draft = |text: &str| {
            let d = Draft::write("it was not sent", "ytrack-test-", text).unwrap();
            let path = d.path.clone();
            (Some(d), path)
        };
        let (d, path) = draft("one\n");
        d.as_ref().unwrap().add("two\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        assert_eq!(
            d.as_ref().unwrap().note,
            format!(
                "! it was not sent; your text is saved in {}\n",
                path.display()
            )
        );
        assert!(Draft::settle(d, Ok(())).is_ok());
        assert!(!path.exists());

        let (d, path) = draft("one");
        assert!(Draft::settle(d, Err::<(), _>(Fault::Cancelled)).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one");
        std::fs::remove_file(path).unwrap();

        // The editor's file is the draft.
        let path = temp_file("ytrack-test-", ".md", "raw  \n").unwrap();
        *edited() = Some(path.clone());
        let d = Draft::keep("it was not sent", "raw").unwrap();
        assert_eq!(d.path, path);
        assert!(edited().is_none() && Draft::keep("it was not sent", "raw").is_none());
        d.tell();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "raw  \n");
        std::fs::remove_file(path).unwrap();

        #[cfg(unix)]
        given_an_editor();
    }

    #[cfg(unix)]
    fn given_an_editor() {
        let dir = std::env::temp_dir().join(format!("ytrack-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let seen = dir.join("seen");
        let run = |script: &str, initial: &str| {
            let command = format!(
                "sh -c 'printf %s \"$0\" > \"{}\"; {script}'",
                seen.display()
            );
            let got = edit(&command, "it was not sent", initial);
            let path = PathBuf::from(std::fs::read_to_string(&seen).unwrap());
            let left = std::fs::read_to_string(&path).ok();
            let _ = std::fs::remove_file(path);
            (got, left, edited().take().is_some())
        };
        let (got, left, sent) = run("printf \" more\\n\" >> \"$0\"", "some");
        assert_eq!(got.unwrap(), "some more");
        assert_eq!((left.as_deref(), sent), (Some("some more\n"), true));
        let (got, left, sent) = run("printf \" more\" >> \"$0\"; exit 3", "some");
        let message = "editor \"sh\" exited with status 3";
        assert_eq!(got.unwrap_err().message(), message);
        assert_eq!((left.as_deref(), sent), (Some("some more"), false));
        let (got, left, _) = run("exit 3", "some");
        assert_eq!((got.unwrap_err().message(), left), (message, None));
        for end in ["kill -INT $$; sleep 5", "exit 130"] {
            let (got, left, _) = run(&format!("printf x > \"$0\"; {end}"), "");
            assert!(matches!(got, Err(Fault::Cancelled)), "{end}");
            assert_eq!(left.as_deref(), Some("x"), "{end}");
        }
        std::fs::remove_dir_all(dir).unwrap();
        let f = edit("no-such-editor-here", "it was not sent", "").unwrap_err();
        assert!(f.message().ends_with("executable file not found in $PATH"));
    }
}
