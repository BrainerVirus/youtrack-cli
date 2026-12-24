//! Creating and changing issues.

mod command;
mod html;
mod link;
mod save;
mod toggle;

use std::io::IsTerminal;

use super::model::{Issue, projection};
use super::{issue_url, not_found, parse_ref};
use crate::auth::prompt::{self, Answer, Cancelled};
use crate::config::{App, Config, Host};
use crate::fault::{Fault, Result, quoted, usage};
use crate::fields::resolve::same_text;
use crate::fields::wire::{decode, fetch, send};
use crate::flags::Parsed;
use crate::http::{Client, escape_segment};
use crate::output::{Style, paint, print, sanitize};

const ONE_ISSUE: &str = "expected one issue ID or URL, e.g. APP-123";

/// Runs the command at `path`.
pub fn run(app: &App, path: &str, p: &Parsed) -> Result<()> {
    match path {
        "issue create" => save::create(app, p),
        "issue edit" => save::edit(app, p),
        "issue command" => command::run(app, p),
        "issue delete" => delete(app, p),
        "issue link" => link::link(app, p),
        "issue unlink" => link::unlink(app, p),
        _ => toggle::run(app, path, p),
    }
}

fn answered<T>(answer: Answer<T>) -> Result<T> {
    match answer? {
        Ok(value) => Ok(value),
        Err(Cancelled) => Err(Fault::Cancelled),
    }
}

/// Says that a change was made, on a terminal only.
fn done(app: &App, msg: &str) {
    if std::io::stderr().is_terminal() {
        confirm_line(app, msg);
    }
}

fn confirm_line(app: &App, msg: &str) {
    eprintln!("{} {msg}", paint(app.io.err_color, Style::Green, "✓"));
}

/// One line per issue: its ID and web address.
fn print_issue(host: &Host, id: &str) -> Result<()> {
    print(format!("{id}\t{}\n", issue_url(host, id)).as_bytes())
}

const ISSUE: &str = "adapter.wireIssue";

fn issue_path(id: &str) -> String {
    format!("/api/issues/{}", escape_segment(id))
}

/// Asks for an issue with these attributes, or sends `body` and gets them back. The answer is known
/// to decode, so that a bad one is reported before anything else happens.
fn ask_issue(c: &Client, path: &str, body: Option<&str>, attrs: &[String]) -> Result<Vec<u8>> {
    let path = format!("{path}?fields={}", projection(attrs).0);
    let method = if body.is_some() { "POST" } else { "GET" };
    let got = fetch(c, method, &path, body)?;
    decode::<Issue>(&path, &got, ISSUE)?;
    Ok(got)
}

/// The issue in an answer of `ask_issue`.
fn issue_in(body: &[u8]) -> Result<Issue<'_>> {
    decode("", body, ISSUE)
}

fn text(s: &Option<String>) -> &str {
    s.as_deref().unwrap_or_default()
}

/// The start of a text on one line, for a question.
fn excerpt(s: &str) -> String {
    let line = sanitize(s, true);
    let line = line.trim();
    if line.chars().count() <= 60 {
        return line.into();
    }
    let start: String = line.chars().take(59).collect();
    format!("{}…", start.trim())
}

fn delete(app: &App, p: &Parsed) -> Result<()> {
    p.exact_args(1, ONE_ISSUE)?;
    let issue = parse_ref(&p.args[0])?;
    let yes = p.on("yes");
    if !yes && !app.io.can_prompt() {
        return usage("`--yes` is required to delete an issue when not running interactively");
    }
    let c = Config::load()?;
    // An issue URL on an unknown host fails for want of a login, as in a read.
    let service_url = issue.picks(app, &c, false)?;
    app.with_issue_host_in(&c, &issue.id, service_url, true, |client, host| {
        let mut id = issue.id.clone();
        if !yes {
            let attrs = ["idReadable", "summary"].map(String::from);
            let got = ask_issue(client, &issue_path(&id), None, &attrs)
                .map_err(|f| not_found(f, client, host, &id))?;
            let found = issue_in(&got)?;
            id = text(&found.id_readable).into();
            let question = format!(
                "Delete issue {id}, {}, with its comments, attachments and work items? This cannot be undone.",
                quoted(&excerpt(text(&found.summary)))
            );
            if !answered(prompt::terminal().confirm(&question))? {
                return Err(Fault::Cancelled);
            }
        }
        send(client, "DELETE", &issue_path(&id), None)
            .map_err(|f| not_found(f, client, host, &id))?;
        done(app, &format!("Deleted issue {id}"));
        Ok(())
    })
}

/// Whether two issue URLs name one service.
fn same_service(a: &str, b: &str) -> bool {
    same_text(a.trim_end_matches('/'), b.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_long_or_untidy_summary_the_question_shows_one_short_line() {
        assert_eq!(excerpt("  a\nb\x1b "), "a b");
        assert_eq!(excerpt(&"é".repeat(60)), "é".repeat(60));
        assert_eq!(excerpt(&"é".repeat(61)), format!("{}…", "é".repeat(59)));
    }
}
