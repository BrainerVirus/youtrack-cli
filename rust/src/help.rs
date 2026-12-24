//! `ytrack help`, and the colors of every command's help.

use crate::fault::{Fault, Result, guidance, quoted};
use crate::flags::{CmdSpec, command_path, load_spec, suggest_commands};
use crate::output::{Io, Style, paint, print};

/// Prints a command's help.
pub fn show(io: &Io, spec: &CmdSpec) -> Result<()> {
    if io.color {
        print(styled(&spec.help, &command_path(&spec.path)).as_bytes())
    } else {
        print(spec.help.as_bytes())
    }
}

/// `ytrack help <command>`: words after a known command are ignored.
pub fn run(io: &Io, words: &[String]) -> Result<()> {
    let root = || load_spec("").ok_or_else(|| Fault::Other("broken command spec".into()));
    let mut spec = root()?;
    for w in words {
        match spec.child(w) {
            Some(next) => spec = next,
            None if spec.path.is_empty() => {
                // Without the flags cobra adds only to a command it runs.
                let help = &spec.help;
                let usage = &help[help.find("Usage:\n").unwrap_or_default()..];
                let own = |l: &&str| !l.contains("--help[=") && !l.contains("--version[=");
                let usage: String = usage.split_inclusive('\n').filter(own).collect();
                let shown: Vec<String> = words.iter().map(|w| raw_quoted(w)).collect();
                let mut near = guidance(&suggest_commands("", words));
                if !near.is_empty() {
                    near.push('\n');
                }
                let msg = format!("Unknown help topic [{}]\n{near}{usage}", shown.join(" "));
                return print(msg.as_bytes());
            }
            None => break,
        }
    }
    show(io, &spec)
}

/// Go's %#q: in backquotes, unless the text could not be read back from them.
fn raw_quoted(s: &str) -> String {
    let odd = |c: char| c == '`' || c == '\u{feff}' || (c.is_ascii_control() && c != '\t');
    if s.contains(odd) {
        quoted(s)
    } else {
        format!("`{s}`")
    }
}

fn color(style: Style, s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else {
        paint(true, style, s)
    }
}

/// A help text with bold headings, and with commands and flags in the accent color.
fn styled(help: &str, path: &str) -> String {
    let at = if help.starts_with("Usage:\n") {
        0
    } else {
        help.find("\n\nUsage:\n").map_or(help.len(), |i| i + 2)
    };
    let (about, usage) = help.split_at(at);
    let mut out: Vec<String> = about.split('\n').map(about_line).collect();
    if usage.is_empty() {
        return out.join("\n");
    }
    // The text before "Usage:" ends in a line break.
    out.pop();
    let (mut section, mut column) = ("", None);
    for l in usage.split('\n') {
        if l.ends_with(':') && !l.starts_with(' ') {
            (section, column) = (l, None);
            out.push(color(Style::Bold, l));
            continue;
        }
        out.push(match section {
            _ if l.starts_with("Use \"") => color(Style::Dim, l),
            "Usage:" => match l.strip_prefix("  ").and_then(|l| l.strip_prefix(path)) {
                Some(rest) => format!("  {}{rest}", color(Style::Accent, path)),
                None => l.into(),
            },
            "Examples:" => example_line(l),
            "Available Commands:" if !l.is_empty() => {
                // The descriptions start in one column, one space after the padded names.
                let text = *column.get_or_insert_with(|| {
                    let name = l[2..].find(' ').map_or(l.len(), |i| i + 2);
                    l.len() - l[name..].trim_start().len()
                });
                let name = color(Style::Accent, &l[2..text - 1]);
                format!("  {name}{}", &l[text - 1..])
            }
            "Flags:" | "Global Flags:" => flag_line(l),
            _ => l.into(),
        });
    }
    out.join("\n")
}

fn about_line(l: &str) -> String {
    let heading = l.strip_suffix(':').is_some_and(|h| {
        h.starts_with(|c: char| c.is_ascii_uppercase())
            && h.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
    });
    if heading {
        return color(Style::Bold, l);
    }
    // An environment variable and what it does.
    let name = l.trim_start();
    let indent = &l[..l.len() - name.len()];
    let more = |c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    let (var, rest) = name.split_at(name.find(more).unwrap_or(name.len()));
    let is_var = var.len() > 1 && var.starts_with(|c: char| c.is_ascii_uppercase());
    if !indent.is_empty() && is_var && rest.starts_with("  ") {
        return format!("{indent}{}{rest}", color(Style::Accent, var));
    }
    flag_line(l)
}

/// An indented "-x, --name", then its value and its description, if any.
fn flag_line(l: &str) -> String {
    let text = l.trim_start();
    let indent = &l[..l.len() - text.len()];
    let short = match text.as_bytes() {
        [b'-', c, b',', b' ', ..] if *c != b'-' && !c.is_ascii_whitespace() => 4,
        _ => 0,
    };
    let Some(name) = text[short..].strip_prefix("--") else {
        return l.into();
    };
    let more = |c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let end = name.find(more).unwrap_or(name.len());
    if indent.is_empty() || !name.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return l.into();
    }
    let (flag, rest) = text.split_at(short + 2 + end);
    let value = if rest.starts_with("[=") {
        rest.find(']').map_or(0, |i| i + 1)
    } else if rest.starts_with(' ') && !rest.starts_with("  ") {
        rest[1..].find(' ').map_or(rest.len(), |i| i + 1)
    } else {
        0
    };
    let (value, about) = rest.split_at(value);
    if !about.is_empty() && !about.starts_with("  ") {
        return l.into();
    }
    let (flag, value) = (color(Style::Accent, flag), color(Style::Dim, value));
    format!("{indent}{flag}{value}{about}")
}

/// An indented "$ command", with its "  # comment", if any.
fn example_line(l: &str) -> String {
    let text = l.trim_start();
    let Some(command) = text.strip_prefix("$ ") else {
        return l.into();
    };
    let indent = &l[..l.len() - text.len()];
    let comment = command
        .find(" # ")
        .map_or(command.len(), |i| command[..i].trim_end_matches(' ').len());
    let (command, comment) = command.split_at(comment);
    let (dollar, command) = (color(Style::Dim, "$"), color(Style::Accent, command));
    format!("{indent}{dollar} {command}{}", color(Style::Dim, comment))
}
