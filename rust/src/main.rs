//! ytrack in Rust: command dispatch, help and error printing.

mod api;
mod auth;
mod completion;
mod config;
mod doctor;
mod editor;
mod fault;
mod feedback;
mod fields;
mod flags;
mod fold;
mod help;
mod http;
mod interrupt;
mod issue;
mod jq;
mod keyring;
mod lookup;
mod output;
mod prompt;
mod skill;
mod spec;
mod template;
mod unicode;
mod upgrade;
mod work_item;
mod worktime;

use std::process::ExitCode;

use config::App;
use fault::{Fault, Result, guidance, quoted, usage};
use flags::{
    CmdSpec, Parsed, command_path, load_spec, number_hint, suggest_commands, suggest_flags,
};
use output::{Io, Style, paint, print, sanitize};
use upgrade::notice::Notice;

/// Set by the release build; it must be the plain release version (docs/design/rust-port.md).
const VERSION: &str = match option_env!("YTRACK_VERSION") {
    Some(v) => v,
    None => "dev",
};

/// Walks the command tree as cobra does: flags may come before a subcommand.
fn resolve(mut words: Vec<String>) -> Result<(CmdSpec, Vec<String>)> {
    let mut spec = load_spec("").ok_or_else(|| Fault::Other("broken command spec".into()))?;
    loop {
        let mut at = 0;
        while at < words.len() && words[at].starts_with('-') && words[at].len() > 1 {
            if words[at] == "--" {
                return Ok((spec, words));
            }
            at += if spec.takes_next(&words[at]) { 2 } else { 1 };
        }
        let Some(next) = words.get(at).and_then(|w| spec.child(w)) else {
            return Ok((spec, words));
        };
        words.remove(at);
        spec = next;
    }
}

fn unknown_command<T>(path: &str, words: &[String]) -> Result<T> {
    let msg = format!(
        "unknown command {} for {}",
        quoted(&words[0]),
        quoted(&command_path(path))
    );
    Err(Fault::Usage {
        msg,
        suggest: suggest_commands(path, words),
    })
}

fn run(app: &mut App, spec: CmdSpec, words: &[String], notice: &mut Notice) -> Result<()> {
    let path = spec.path.clone();
    // These have subcommands and also run by themselves.
    let group = !spec.subs.is_empty() && path != "auth paths" && path != "issue comment";
    let p = match Parsed::parse(spec, words) {
        Ok(p) => p,
        Err(f) if group && !f.args.is_empty() => return unknown_command(&path, &f.args),
        Err(f) => {
            let own = load_spec(&path).ok_or_else(|| Fault::Other("broken command spec".into()))?;
            if let Some(fields) = own
                .notes
                .get("help:json-fields")
                .filter(|_| f.msg == "flag needs an argument: --json")
            {
                return usage(format!(
                    "specify one or more comma-separated fields for `--json`:\n  {}",
                    fields.replace(',', "\n  ")
                ));
            }
            let suggest = f.unknown.map_or(vec![], |name| suggest_flags(&own, &name));
            return Err(Fault::Usage {
                msg: f.msg,
                suggest,
            });
        }
    };
    app.host_flag = p.text("host").into();
    app.debug = p.on("debug");
    if p.on("help") {
        return help::show(&app.io, &p.spec);
    }
    if path.is_empty() && p.on("version") {
        return print(format!("ytrack version {VERSION}\n").as_bytes());
    }
    if !path.is_empty() && p.accepted() {
        skill::refresh(app, &path);
        *notice = upgrade::notice::start(app, &path, p.changed("json"));
    }
    if group && !p.args.is_empty() && path != "completion" {
        return unknown_command(&path, &p.args);
    }
    if group {
        return help::show(&app.io, &p.spec);
    }
    match path.as_str() {
        "help" => help::run(&app.io, &p.args),
        path if path.starts_with("issue ") => issue::run(app, path, &p),
        path if path.starts_with("work-item ") => work_item::run(app, path, &p),
        "project fields" => fields::run(app, &path, &p),
        path if path.starts_with("tag ") || path.starts_with("query ") => {
            lookup::run(app, path, &p)
        }
        "feedback" => feedback::run(app, &path, &p),
        "doctor" => doctor::run(app, &path, &p),
        "api" => api::run(app, &p),
        path if path.starts_with("auth ") => auth::run(app, path, &p),
        path if path.starts_with("completion ") => completion::run(app, path, &p),
        path if path.starts_with("skill ") => skill::run(app, path, &p),
        "upgrade" => upgrade::run(app, &p),
        "version" => {
            p.no_args()?;
            print(
                version_text(
                    VERSION,
                    option_env!("YTRACK_COMMIT"),
                    option_env!("YTRACK_DATE"),
                )
                .as_bytes(),
            )
        }
        _ => Err(Fault::Other(format!(
            "`{}` has no code",
            command_path(&path)
        ))),
    }
}

/// The version, with the date and commit that a release build is given.
fn version_text(version: &str, commit: Option<&str>, date: Option<&str>) -> String {
    let given = |v: Option<&str>, before: &str, after: &str| {
        let v = v.filter(|v| !v.is_empty());
        v.map_or(String::new(), |v| format!("{before}{v}{after}"))
    };
    format!(
        "ytrack version {version}{}\n{}",
        given(date, " (", ")"),
        given(commit, "commit ", "\n")
    )
}

/// Checked before parsing, so help and errors honour it.
fn color_off(words: &[String]) -> bool {
    let off = |w: &String| {
        matches!(w.as_str(), "--no-color" | "--no-color=true" | "--json")
            || w.starts_with("--json=")
    };
    words.iter().take_while(|w| *w != "--").any(off)
}

/// Red, with every `command` in it bold.
fn error_line(on: bool, line: &str) -> String {
    if !on {
        return line.into();
    }
    let parts: Vec<&str> = line.split('`').collect();
    let mut out = format!("\x1b[31m{}", parts[0]);
    let mut i = 1;
    while i < parts.len() {
        if i + 1 < parts.len() && !parts[i].is_empty() {
            out += &format!("\x1b[1m`{}`\x1b[0m\x1b[31m{}", parts[i], parts[i + 1]);
            i += 2;
        } else {
            out += &format!("`{}", parts[i]);
            i += 1;
        }
    }
    out + "\x1b[0m"
}

fn report(io: &Io, f: &Fault, ran: &str) {
    match f {
        Fault::Silent(_) => return,
        Fault::Cancelled => return eprintln!("cancelled"),
        _ => {}
    }
    eprintln!(
        "{}",
        error_line(
            io.err_color,
            &format!("ytrack: {}", sanitize(f.message(), false))
        )
    );
    if let Fault::Usage { suggest, .. } = f {
        let g = if suggest.is_empty() {
            load_spec(ran).map_or(String::new(), |s| number_hint(&s, &words()))
        } else {
            guidance(suggest)
        };
        if !g.is_empty() {
            eprintln!("{}", sanitize(&g, false));
        }
        let help = paint(
            io.err_color,
            Style::Bold,
            &format!("{} --help", command_path(ran)),
        );
        eprintln!("Run '{help}' for usage.");
    }
}

/// The command line after the program's name.
fn words() -> Vec<String> {
    std::env::args_os()
        .skip(1)
        .map(|w| w.to_string_lossy().into_owned())
        .collect()
}

fn main() -> ExitCode {
    interrupt::watch();
    let words = words();
    let mut io = Io::system();
    if color_off(&words) {
        (io.color, io.err_color) = (false, false);
    }
    let mut app = App {
        io,
        version: VERSION,
        host_flag: String::new(),
        debug: false,
    };
    let mut ran = String::new();
    if let Some((words, descriptions)) = completion::request(&words) {
        let done = completion::complete(&app, &words, descriptions);
        return ExitCode::from(done.map_or_else(|f| f.exit_code(), |()| 0));
    }
    let mut notice = Notice::default();
    let done = resolve(words).and_then(|(spec, words)| {
        ran.clone_from(&spec.path);
        run(&mut app, spec, &words, &mut notice)
    });
    let code = match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(f) => {
            report(&app.io, &f, &ran);
            ExitCode::from(f.exit_code())
        }
    };
    notice.finish();
    code
}

#[cfg(test)]
mod tests {
    use super::version_text;

    #[test]
    fn given_a_release_build_the_version_has_its_date_and_commit() {
        assert_eq!(
            version_text("1.2.0", Some("abc123"), Some("2026-10-07")),
            "ytrack version 1.2.0 (2026-10-07)\ncommit abc123\n"
        );
        assert_eq!(
            version_text("1.2.0", None, Some("")),
            "ytrack version 1.2.0\n"
        );
    }
}
