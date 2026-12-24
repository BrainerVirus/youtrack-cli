//! Rewrites the failing command line for a public issue.

use super::scrub::is_issue_id;
use crate::flags::{CmdSpec, FlagSpec, load_spec};

/// Flags whose values say how ytrack was used, not on what.
const KEPT: [&str; 5] = ["json", "limit", "comments-limit", "category", "kind"];

/// Finds --name or -x on the command at `path` or one above it.
fn flag(path: &str, word: &str) -> Option<FlagSpec> {
    let long = word.strip_prefix("--");
    let short = word.strip_prefix('-').filter(|s| s.len() == 1);
    let named = |f: &FlagSpec| match long {
        Some(name) => f.name == name,
        None => short.is_some_and(|s| f.short == s),
    };
    let mut at = Some(path);
    while let Some(path) = at {
        let found = load_spec(path)?.flags.into_iter().find(named);
        // --help and the root's --version belong to a command that runs, and here none does.
        let known = |f: &FlagSpec| f.name != "help" && !(path.is_empty() && f.name == "version");
        if let Some(f) = found.filter(known) {
            return Some(f);
        }
        at = match path.rsplit_once(' ') {
            Some((above, _)) => Some(above),
            None => (!path.is_empty()).then_some(""),
        };
    }
    None
}

fn value(f: &FlagSpec, v: &str) -> String {
    let number = !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    let kept = KEPT.contains(&f.name.as_str()) || number || f.kind == "bool";
    if !kept || (f.name == "json" && v.contains(['/', '\\', ':', '@'])) {
        return "<value>".into();
    }
    v.into()
}

/// Keeps the command and flag names, numbers and the values in KEPT; every other argument becomes
/// <PROJ-N>, <value> or <arg>.
pub fn scrub(line: &str) -> String {
    let mut words = split_words(line);
    let own = |w: &String| w == "ytrack" || w.ends_with("/ytrack") || w.ends_with("\\ytrack.exe");
    if words.first().is_some_and(own) {
        words.remove(0);
    }
    let mut out: Vec<String> = vec!["ytrack".into()];
    let mut command: Option<CmdSpec> = load_spec("");
    let mut path = String::new();
    let mut words = words.into_iter();
    while let Some(w) = words.next() {
        if w == "--" {
            out.push(w);
            out.extend(words.map(|_| "<arg>".into()));
            break;
        }
        if !w.starts_with('-') || w == "-" {
            // An argument ends the path of commands.
            command = command.and_then(|c| c.child(&w));
            if let Some(c) = &command {
                path.clone_from(&c.path);
                out.push(path.rsplit(' ').next().unwrap_or_default().into());
            } else {
                out.push(if is_issue_id(&w) { "<PROJ-N>" } else { "<arg>" }.into());
            }
            continue;
        }
        let (name, given) = match w.split_once('=') {
            Some((name, v)) => (name, Some(v)),
            None => (w.as_str(), None),
        };
        match (flag(&path, name), given) {
            (None, Some(_)) => out.push("<flag>=<value>".into()),
            (None, None) => out.push("<flag>".into()),
            (Some(f), Some(v)) => out.push(format!("{name}={}", value(&f, v))),
            (Some(f), None) => {
                out.push(name.into());
                if f.kind != "bool" && f.no_opt.is_empty() {
                    out.extend(words.next().map(|v| value(&f, &v)));
                }
            }
        }
    }
    out.join(" ")
}

/// Splits a line as a shell does in simple cases: blanks, both quotes and backslashes.
fn split_words(line: &str) -> Vec<String> {
    let (mut words, mut word, mut quote, mut escaped) = (vec![], None::<String>, None, false);
    for c in line.chars() {
        match (quote, c) {
            _ if escaped => {
                word.get_or_insert_default().push(c);
                escaped = false;
            }
            (Some(q), c) if c == q => quote = None,
            (None | Some('"'), '\\') => {
                word.get_or_insert_default();
                escaped = true;
            }
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                word.get_or_insert_default();
                quote = Some(c);
            }
            (None, ' ' | '\t' | '\n') => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_command_line_it_keeps_only_names_and_safe_values() {
        for (line, want) in [
            (
                "ytrack issue list -q 'project: KRN for: me' --json idReadable,summary --limit 5 --all",
                "ytrack issue list -q <value> --json idReadable,summary --limit 5 --all",
            ),
            (
                "ytrack --host acme.youtrack.cloud issue view KRN-42 --comments",
                "ytrack --host <value> issue view <PROJ-N> --comments",
            ),
            (
                "issue view https://acme.youtrack.cloud/issue/KRN-42",
                "ytrack issue view <arg>",
            ),
            (
                "/usr/local/bin/ytrack issue ls --query=\"State: Open\" --host=acme.youtrack.cloud",
                "ytrack issue list --query=<value> --host=<value>",
            ),
            (
                "ytrack work-item ls APP-1 list --since 2026-01-01",
                "ytrack work-item list <PROJ-N> <arg> --since <value>",
            ),
            (
                "ytrack issue list --secret-flag x",
                "ytrack issue list <flag> <arg>",
            ),
            ("ytrack issue view -- APP-1", "ytrack issue view -- <arg>"),
            (
                "ytrack issue list --json=a@b --json a:b --limit=x",
                "ytrack issue list --json=<value> --json <value> --limit=x",
            ),
        ] {
            assert_eq!(scrub(line), want, "{line}");
        }
    }

    #[test]
    fn given_quotes_and_escapes_it_splits_like_a_shell() {
        let words = split_words(r#"a 'b c' "d \" e" f\ g '' 'h\'"#);
        assert_eq!(words, ["a", "b c", "d \" e", "f g", "", "h\\"]);
    }
}
