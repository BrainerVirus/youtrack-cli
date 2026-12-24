//! Text written by the user: from a flag, a file, standard input or their editor.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

/// The text after the user edited `initial` in a file ending in `suffix`. The editor writes to
/// stderr, so stdout stays clean.
fn edit(command: &str, suffix: &str, initial: &str) -> Result<String> {
    let path = temp_file("ytrack-", suffix, initial).map_err(|e| Fault::Other(os_error(&e)))?;
    let text = run(command, &path)
        .and_then(|()| std::fs::read(&path).map_err(|e| Fault::Other(os_error(&e))));
    let _ = std::fs::remove_file(&path);
    text.map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Where a text comes from: `--<name>`, `--<name>-file` or `--editor`.
pub struct Source {
    what: &'static str,
    text: Option<String>,
    file: String,
    pub editor: bool,
}

impl Source {
    /// --body, --body-file and --editor. Without any, the editor when the user can be asked.
    pub fn body(app: &App, p: &Parsed) -> Result<Source> {
        let mut s = Source::from_flags(p, "body", "comment")?;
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

    /// --description, --description-file and --editor, of which none has to be given.
    pub fn description(app: &App, p: &Parsed) -> Result<Source> {
        let s = Source::from_flags(p, "description", "description")?;
        if s.editor && !app.io.can_prompt() {
            return usage(
                "`--editor` needs a terminal; use `--description` or `--description-file` instead",
            );
        }
        Ok(s)
    }

    fn from_flags(p: &Parsed, name: &str, what: &'static str) -> Result<Source> {
        let s = Source {
            what,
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
    /// signal waits for the editor to end. A comment is then still to be kept with `Draft::keep`.
    pub fn read(&self, initial: &str) -> Result<String> {
        if self.editor {
            interrupt::hold();
            let text = edit(&command(), ".md", initial)
                .map(|t| t.trim_end_matches([' ', '\t', '\r', '\n']).to_string());
            let keeps = self.what == "comment";
            if keeps && text.as_ref().is_ok_and(|t| !t.trim().is_empty()) {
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

/// Text from the editor, in a file while it is being sent, so that a failure or Ctrl-C never loses
/// it. The file goes when this is dropped, unless `tell` was called.
pub struct Draft {
    path: PathBuf,
    note: String,
    guard: Option<interrupt::Guard>,
}

impl Draft {
    /// `what` says what did not happen if it fails, such as "the comment was not posted". Ends the
    /// command here when a signal came while the text was written.
    pub fn keep(what: &str, text: &str) -> Option<Draft> {
        let path = temp_file("ytrack-comment-", ".md", text).ok();
        let draft = path.map(|path| {
            let note = format!("! {what}; your text is saved in {}\n", path.display());
            let guard = Some(interrupt::on_cancel(None, &note));
            Draft { path, note, guard }
        });
        if interrupt::release() {
            if let Some(draft) = draft {
                draft.tell();
            }
            eprintln!("cancelled");
            std::process::exit(2);
        }
        draft
    }

    /// Says where the text is and leaves it there.
    pub fn tell(mut self) {
        eprint!("{}", self.note);
        self.path = PathBuf::new();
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

    #[cfg(unix)]
    #[test]
    fn given_an_editor_it_returns_what_was_written_and_reports_its_failure() {
        let text = edit("sh -c 'printf \" more\" >> \"$0\"'", ".md", "some").unwrap();
        assert_eq!(text, "some more");
        let f = edit("sh -c 'exit 3'", ".md", "").unwrap_err();
        assert_eq!(f.message(), "editor \"sh\" exited with status 3");
        let f = edit("no-such-editor-here", ".md", "").unwrap_err();
        assert!(f.message().ends_with("executable file not found in $PATH"));
    }
}
