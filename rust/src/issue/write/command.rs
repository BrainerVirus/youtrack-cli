//! `ytrack issue command`.

use serde::Deserialize;

use super::super::keywords::command_rewrites;
use super::super::{Ref, issue_url, not_found, on_issue, parse_ref, shell_arg};
use super::html::plain_text;
use super::{done, print_issue, same_service};
use crate::config::{App, Host};
use crate::fault::{Fault, Result, quoted, usage};
use crate::fields::from_issue;
use crate::fields::resolve::resolve_field;
use crate::fields::wire::{decode, fetch, json_text, or_default, wrap};
use crate::flags::Parsed;
use crate::fold::same_text;
use crate::http::Client;
use crate::issue::model::json_list;
use crate::output::{json_fields, json_str, print, sanitize, write_json};

/// One part of a command as YouTrack understood it.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Part {
    #[serde(deserialize_with = "or_default")]
    description: String,
    #[serde(deserialize_with = "or_default")]
    error: bool,
}

/// A completion. Its range counts UTF-16 units, as YouTrack does.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Suggestion {
    #[serde(deserialize_with = "or_default")]
    option: String,
    #[serde(deserialize_with = "or_default")]
    description: String,
    #[serde(deserialize_with = "or_default")]
    prefix: String,
    #[serde(deserialize_with = "or_default")]
    suffix: String,
    #[serde(deserialize_with = "or_default")]
    completion_start: i64,
    #[serde(deserialize_with = "or_default")]
    completion_end: i64,
}

impl Suggestion {
    /// The whole command with the completion in place.
    fn apply(&self, text: &str) -> String {
        let units: Vec<u16> = text.encode_utf16().collect();
        let at = |n: i64| usize::try_from(n).unwrap_or(0).min(units.len());
        let start = at(self.completion_start);
        let end = at(self.completion_end).max(start);
        let part = String::from_utf16_lossy;
        format!(
            "{}{}{}{}{}",
            part(&units[..start]),
            self.prefix,
            self.option,
            self.suffix,
            part(&units[end..])
        )
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Answer {
    /// None when YouTrack sent none, which is not an empty list: see `rewritten`.
    commands: Option<Vec<Part>>,
    #[serde(deserialize_with = "or_default")]
    suggestions: Vec<Suggestion>,
}

impl Answer {
    fn failed(&self) -> bool {
        self.commands.iter().flatten().any(|p| p.error)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Apply,
    Preview,
    Assist,
}

/// The issues a command changes and what goes with it.
pub struct Order<'a> {
    pub ids: &'a [&'a str],
    pub comment: &'a str,
    pub silent: bool,
}

const PARTS: &str = "commands(description,error,delete)";
const GO_ANSWER: &str = r#"struct { Commands []adapter.ParsedCommand "json:\"commands\"" }"#;

impl Order<'_> {
    fn body(&self, query: &str, preview: bool) -> String {
        let mut b = String::from("{");
        if preview {
            b += &format!("\"caret\":{},", query.encode_utf16().count());
        } else if !self.comment.is_empty() {
            b += &format!("\"comment\":{},", json_text(self.comment));
        }
        b += "\"issues\":[";
        for (i, id) in self.ids.iter().enumerate() {
            let sep = if i > 0 { "," } else { "" };
            let database = id.starts_with(|c: char| c.is_ascii_digit());
            let key = if database { "id" } else { "idReadable" };
            b += &format!("{sep}{{\"{key}\":{}}}", json_text(id));
        }
        b += &format!("],\"query\":{}", json_text(query));
        if self.silent && !preview {
            b += ",\"silent\":true";
        }
        b + "}"
    }

    fn ask(&self, c: &Client, query: &str, ask: Ask) -> Result<Answer> {
        let (path, go) = match ask {
            Ask::Apply => (format!("/api/commands?fields={PARTS}"), GO_ANSWER),
            Ask::Preview => (format!("/api/commands/assist?fields={PARTS}"), GO_ANSWER),
            Ask::Assist => (
                format!(
                    "/api/commands/assist?fields={PARTS},suggestions(option,description,prefix,suffix,completionStart,completionEnd)"
                ),
                r#"struct { Commands []adapter.ParsedCommand "json:\"commands\""; Suggestions []adapter.Suggestion "json:\"suggestions\"" }"#,
            ),
        };
        let body = self.body(query, ask != Ask::Apply);
        decode(&path, &fetch(c, "POST", &path, Some(&body))?, go)
    }

    /// Applies a command that was not typed by the user.
    pub fn apply(&self, c: &Client, query: &str) -> Result<()> {
        self.ask(c, query, Ask::Apply).map(|_| ())
    }

    /// The first rewrite of the keywords "for" and "in" that YouTrack understands in every part, with
    /// its preview, for a command it did not understand: `answer` has a failed part, or is None after
    /// a refusal. Nothing is applied here.
    fn rewritten(
        &self,
        c: &Client,
        query: &str,
        answer: Option<&Answer>,
    ) -> Option<(String, Answer)> {
        if answer.is_some_and(|a| a.commands.is_some() && !a.failed()) {
            return None;
        }
        for alt in command_rewrites(query) {
            let check = self.ask(c, &alt, Ask::Preview).ok()?;
            if check.commands.as_ref().is_some_and(|p| !p.is_empty()) && !check.failed() {
                return Some((alt, check));
            }
        }
        None
    }
}

/// Says that the command sent is not the one typed.
fn note_rewrite(verb: &str, sent: &str, typed: &str) {
    eprintln!(
        "note: {verb} {} for {}: YouTrack translates the keywords \"for\" and \"in\" into the instance's language, and understands the field names everywhere",
        quoted(&sanitize(sent, true)),
        quoted(&sanitize(typed, true))
    );
}

/// The project key of a readable ID, in capitals.
fn project(id: &str) -> Option<String> {
    let (key, _) = id.rsplit_once('-')?;
    key.starts_with(|c: char| c.is_ascii_alphabetic())
        .then(|| key.to_ascii_uppercase())
}

/// A line for a rejected command that starts with nearly the name of a field: the field, and the
/// --field that sets it in any language. "" without one.
fn field_hint(c: &Client, id: &str, command: &str) -> String {
    let words: Vec<&str> = command.split_whitespace().collect();
    let Some(defs) = from_issue(c, id).ok().filter(|d| !d.is_empty()) else {
        return String::new();
    };
    let leads: Vec<String> = (1..=words.len().min(3))
        .rev()
        .map(|n| words[..n].join(" "))
        .collect();
    let known = |lead: &String| defs.iter().any(|d| same_text(&d.name, lead));
    if leads.iter().any(known) {
        return String::new();
    }
    for lead in &leads {
        let close = match resolve_field(&defs, lead, "") {
            Ok((i, note)) if !note.is_empty() => vec![defs[i].name.clone()],
            Ok(_) => vec![],
            Err(unknown) => unknown.suggest,
        };
        if let [name] = &close[..] {
            return format!(
                "\ndid you mean field {}? `ytrack issue edit {id} --field {}` sets it through the REST API, without command words",
                quoted(name),
                shell_arg(&format!("{name}=<value>"))
            );
        }
    }
    String::new()
}

/// Explains a 403 to --silent: what applies the same change without it, and who can grant it.
fn silent_refused(f: Fault, app: &App, p: &Parsed, ids: &[&str], query: &str) -> Fault {
    let mut projects: Vec<String> = vec![];
    for id in ids {
        match project(id) {
            Some(p) if !projects.contains(&p) => projects.push(p),
            Some(_) => {}
            None => {
                projects.clear();
                break;
            }
        }
    }
    let list = projects.join(", ");
    let (place, admin) = match projects.len() {
        0 => ("in the project".into(), "a project admin".into()),
        1 => (
            format!("in project {list}"),
            format!("a {list} project admin"),
        ),
        _ => (
            format!("in projects {list}"),
            format!("an admin of projects {list}"),
        ),
    };
    let mut retry = String::from("ytrack issue command");
    for a in &p.args[..p.args.len() - 1] {
        retry += &format!(" {}", shell_arg(a));
    }
    retry += &format!(" {}", shell_arg(query));
    for (flag, value) in [("--comment", p.text("comment")), ("--host", &app.host_flag)] {
        if !value.is_empty() {
            retry += &format!(" {flag} {}", shell_arg(value));
        }
    }
    wrap(f, |why| {
        format!(
            "{why}\nnothing was changed: --silent needs the Apply Commands Silently permission {place}, which this account does not have\nto apply it and notify watchers, run: {retry}\nto apply changes silently, ask {admin} for Apply Commands Silently"
        )
    })
}

pub fn run(app: &App, p: &Parsed) -> Result<()> {
    let Some((query, issues)) = p.args.split_last().filter(|(_, i)| !i.is_empty()) else {
        return usage(
            "expected one or more issue IDs or URLs and a command, e.g. APP-123 'State Fixed'",
        );
    };
    let json = json_fields(p)?;
    let (mut refs, mut service_url) = (vec![], String::new());
    for arg in issues {
        let r = parse_ref(arg)?;
        if !r.service_url.is_empty() {
            if !service_url.is_empty() && !same_service(&service_url, &r.service_url) {
                return usage(format!(
                    "issue URLs on different hosts ({service_url}, {}); run one command per host",
                    r.service_url
                ));
            }
            service_url.clone_from(&r.service_url);
        }
        refs.push(r);
    }
    let query = query.trim();
    if query.is_empty() {
        return usage("the command is empty");
    }
    let (assist, silent) = (p.on("assist"), p.on("silent"));
    let dry_run = assist || p.on("dry-run");
    if dry_run && (silent || p.changed("comment")) {
        return usage(
            "`--dry-run` and `--assist` apply nothing, so `--comment` and `--silent` do not apply",
        );
    }
    let ids: Vec<&str> = refs.iter().map(|r| r.id.as_str()).collect();
    // The host that owns the project can be found only when all issues share one.
    let first = project(ids[0]);
    let shared = ids.iter().all(|id| project(id) == first);
    let subject = Ref {
        id: if shared { ids[0].into() } else { String::new() },
        service_url,
    };
    let order = Order {
        ids: &ids,
        comment: p.text("comment"),
        silent,
    };
    let ask = match (assist, dry_run) {
        (true, _) => Ask::Assist,
        (_, true) => Ask::Preview,
        _ => Ask::Apply,
    };
    on_issue(app, &subject, true, |c, host| {
        let list = ids.join(", ");
        let mut sent = query.to_string();
        let mut asked = order.ask(c, query, ask);
        match &asked {
            Ok(answer) if ask != Ask::Apply => {
                if let Some((alt, check)) = order.rewritten(c, query, Some(answer)) {
                    let better = if assist {
                        order.ask(c, &alt, Ask::Assist)
                    } else {
                        Ok(check)
                    };
                    if better.is_ok() {
                        note_rewrite("previewing", &alt, query);
                        (sent, asked) = (alt, better);
                    }
                }
            }
            Err(Fault::Api { status: 400, .. }) if ask == Ask::Apply => {
                if let Some((alt, _)) = order.rewritten(c, query, None) {
                    asked = order.ask(c, &alt, Ask::Apply);
                    if asked.is_ok() {
                        note_rewrite("applying", &alt, query);
                        sent = alt;
                    }
                }
            }
            _ => {}
        }
        let answer = asked.map_err(|f| match f {
            f if ask != Ask::Apply => not_found(f, c, host, &list),
            f @ Fault::Api { status: 403, .. } if silent => silent_refused(f, app, p, &ids, query),
            f @ Fault::Api { status: 400, .. } => {
                let more = format!(
                    "\nnothing was changed; `ytrack issue command {} '{}' --dry-run` shows how YouTrack parses each part (command words follow the instance's language){}",
                    ids.join(" "),
                    query.replace('\'', "'\\''"),
                    field_hint(c, ids[0], query)
                );
                wrap(f, |why| format!("{why}{more}"))
            }
            f => not_found(f, c, host, &list),
        })?;
        if let Some(names) = &json {
            write_json(
                &app.io,
                p,
                &export(names, &ids, host, &sent, dry_run, &answer),
            )?;
        } else if dry_run {
            let mut out = String::new();
            for part in answer.commands.iter().flatten() {
                let mark = if part.error { "! " } else { "  " };
                let text = sanitize(&plain_text(&part.description), true);
                out += &format!("{mark}{text}\n");
            }
            for s in &answer.suggestions {
                out += &format!(
                    "> {}\t{}\n",
                    sanitize(&s.apply(&sent), true),
                    sanitize(&plain_text(&s.description), true)
                );
            }
            print(out.as_bytes())?;
        } else {
            for id in &ids {
                print_issue(host, id)?;
            }
            let shown = quoted(&sanitize(&sent, true));
            done(app, &format!("Applied {shown} to {list}"));
        }
        if !dry_run {
            return Ok(());
        }
        if answer.commands.iter().flatten().next().is_none() {
            return Err(Fault::Other(
                "YouTrack did not recognize the command".into(),
            ));
        }
        if answer.failed() {
            return Err(Fault::Other(format!(
                "YouTrack cannot apply part of the command (marked !); nothing was changed{}",
                field_hint(c, ids[0], query)
            )));
        }
        if json.is_none() && std::io::IsTerminal::is_terminal(&std::io::stderr()) {
            eprintln!("Dry run: nothing was applied to {list}");
        }
        Ok(())
    })
}

fn export(
    names: &[String],
    ids: &[&str],
    host: &Host,
    sent: &str,
    dry_run: bool,
    answer: &Answer,
) -> Vec<u8> {
    let mut out = vec![];
    for (i, name) in names.iter().enumerate() {
        let sep = if i > 0 { ',' } else { '{' };
        out.extend(format!("{sep}\"{name}\":").as_bytes());
        match name.as_str() {
            "issue" => json_str(&mut out, ids[0]),
            "url" => json_str(&mut out, &issue_url(host, ids[0])),
            "command" => json_str(&mut out, sent),
            "dryRun" => out.extend(dry_run.to_string().as_bytes()),
            "issues" => json_list(&mut out, ids, |out, id| {
                out.extend(b"{\"issue\":");
                json_str(out, id);
                out.extend(b",\"url\":");
                json_str(out, &issue_url(host, id));
                out.push(b'}');
            }),
            "commands" => json_list(&mut out, answer.commands.iter().flatten(), |out, part| {
                out.extend(b"{\"description\":");
                json_str(out, &part.description);
                out.extend(format!(",\"error\":{}}}", part.error).as_bytes());
            }),
            _ => json_list(&mut out, &answer.suggestions, |out, s| {
                out.extend(b"{\"command\":");
                json_str(out, &s.apply(sent));
                out.extend(b",\"description\":");
                json_str(out, &s.description);
                out.extend(b",\"option\":");
                json_str(out, &s.option);
                out.push(b'}');
            }),
        }
    }
    out.extend(b"}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_completion_it_replaces_its_range_in_utf16_units() {
        let s = |start, end| Suggestion {
            option: "Fixed".into(),
            prefix: "{".into(),
            suffix: "}".into(),
            completion_start: start,
            completion_end: end,
            ..Suggestion::default()
        };
        assert_eq!(s(3, 5).apply("😀 Fi x"), "😀 {Fixed} x");
        assert_eq!(s(4, 2).apply("abcdef"), "abcd{Fixed}ef");
        assert_eq!(s(-3, 99).apply("abc"), "{Fixed}");
    }

    #[test]
    fn given_an_order_it_writes_what_go_writes() {
        let order = Order {
            ids: &["NSR-40", "2-41"],
            comment: "a <b>",
            silent: true,
        };
        assert_eq!(
            order.body("tag R&D 😀", false),
            r#"{"comment":"a \u003cb\u003e","issues":[{"idReadable":"NSR-40"},{"id":"2-41"}],"query":"tag R\u0026D 😀","silent":true}"#
        );
        assert_eq!(
            order.body("tag 😀", true),
            r#"{"caret":6,"issues":[{"idReadable":"NSR-40"},{"id":"2-41"}],"query":"tag 😀"}"#
        );
    }
}
