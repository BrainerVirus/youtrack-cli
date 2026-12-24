//! `ytrack issue create` and `ytrack issue edit`.

use std::io::IsTerminal;

use jiff::tz::TimeZone;
use serde::Deserialize;

use super::super::{not_found, on_issue, parse_ref, shell_arg};
use super::command::Order;
use super::toggle::current_user;
use super::{ONE_ISSUE, answered, ask_issue, done, issue_in, issue_path, print_issue, text};
use crate::config::{App, Config, Host};
use crate::editor::{Draft, Source};
use crate::fault::{Fault, Result, quoted, usage};
use crate::fields::define::Definition;
use crate::fields::encode::{Context, How, Schedule, Write};
use crate::fields::resolve::resolve_field;
use crate::fields::wire::{get, json_text, or_default, pages, send, wrap};
use crate::fields::{Project, borrowed, field_users, find_project, from_settings};
use crate::flags::Parsed;
use crate::fold::same_text;
use crate::http::{Client, escape_segment};
use crate::output::{json_fields, json_str, sanitize, write_json};
use crate::prompt;
use crate::worktime::zone;

/// The --field values and --assignee as names and values.
fn assignments(p: &Parsed) -> Result<Vec<(String, String)>> {
    let mut raw = p.list("field").to_vec();
    if p.changed("assignee") {
        raw.push(format!("Assignee={}", p.text("assignee")));
    }
    let mut out: Vec<(String, String)> = vec![];
    for r in &raw {
        let Some((name, value)) = r
            .split_once('=')
            .map(|(n, v)| (n.trim(), v))
            .filter(|(n, _)| !n.is_empty())
        else {
            return usage(format!(
                "invalid --field {}: expected Name=Value",
                quoted(r)
            ));
        };
        if out.iter().any(|(n, _)| same_text(n, name)) {
            return usage(format!(
                "field {} is given more than once; list multiple values as Name=a,b",
                quoted(name)
            ));
        }
        out.push((name.into(), value.into()));
    }
    Ok(out)
}

/// Encodes field values for one project. The definitions and the current user are read at most once.
struct Writer<'a> {
    c: &'a Client,
    project: &'a Project,
    zone: TimeZone,
    /// The issue being edited; None when creating one.
    issue: Option<&'a str>,
    defs: Vec<Definition>,
    /// Set when `defs` came from an issue, because the settings are not readable.
    borrowed: bool,
    me: String,
}

impl Writer<'_> {
    fn load(&mut self) -> Result<()> {
        self.defs = from_settings(self.c, self.project, false)?;
        if !self.defs.is_empty() {
            return Ok(());
        }
        self.borrowed = true;
        self.defs = borrowed(self.c, self.project, self.issue)?;
        if !self.defs.is_empty() {
            return Ok(());
        }
        let (how, id) = match self.issue {
            Some(id) => ("; run ", id),
            None => ("; create the issue without --field, then run ", "<ID>"),
        };
        Err(Fault::Other(format!(
            "cannot read the custom fields of project {} (your account cannot read the project settings and no issue showed them){how}`ytrack issue command {id} '<Name> <Value>'` instead",
            self.project.short_name
        )))
    }

    /// The write a typed name and value mean. Each name or value written in place of the text typed
    /// is noted on stderr.
    fn resolve(&mut self, name: &str, raw: &str) -> Result<Write> {
        if self.defs.is_empty() {
            self.load()?;
        }
        let (at, note) = resolve_field(&self.defs, name, &self.project.short_name)
            .map_err(|unknown| Fault::Other(unknown.msg))?;
        let mut say = |note: &str| eprintln!("note: {note}");
        if !note.is_empty() {
            say(&note);
        }
        let d = &mut self.defs[at];
        if d.needs_users() && !matches!(raw.trim(), "" | "me") {
            d.users = Some(match field_users(self.c, &self.project.id, &d.id) {
                Ok(users) => users,
                // Without the settings the users are not readable: YouTrack checks the login.
                Err(_) if self.borrowed => vec![],
                Err(f) => {
                    let field = quoted(&d.name);
                    return Err(wrap(f, |why| {
                        format!("reading the users of field {field}: {why}")
                    }));
                }
            });
        }
        let (c, me) = (self.c, &mut self.me);
        let mut cx = Context {
            zone: &self.zone,
            note: &mut say,
            me: &mut || {
                if me.is_empty() {
                    *me = current_user(c)?;
                }
                Ok(me.clone())
            },
        };
        self.defs[at].encode(raw, &mut cx)
    }
}

/// Encodes the assignments, in order.
fn encode(
    c: &Client,
    project: &Project,
    issue: Option<&str>,
    assigns: &[(String, String)],
) -> Result<Vec<Write>> {
    let mut w = Writer {
        c,
        project,
        zone: zone(&Config::load()?)?,
        issue,
        defs: vec![],
        borrowed: false,
        me: String::new(),
    };
    let mut out: Vec<Write> = vec![];
    for (i, (name, raw)) in assigns.iter().enumerate() {
        let write = w.resolve(name, raw)?;
        if let Some(prev) = out.iter().position(|o| o.name == write.name) {
            return usage(format!(
                "{} and {} both set field {}; give it once",
                quoted(&assigns[prev].0),
                quoted(&assigns[i].0),
                quoted(&write.name)
            ));
        }
        out.push(write);
    }
    Ok(out)
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Tag {
    #[serde(deserialize_with = "or_default")]
    id: String,
    #[serde(deserialize_with = "or_default")]
    name: String,
}

/// The tags called `names`, exactly or else ignoring case.
fn resolve_tags(c: &Client, names: &[String]) -> Result<Vec<Tag>> {
    if names.is_empty() {
        return Ok(vec![]);
    }
    let path = "/api/tags?fields=id,name,owner(login)";
    let all: Vec<Tag> = pages(c, path, "[]adapter.wireTag")?;
    let find = |name: &String| {
        let exact = all.iter().find(|t| t.name == *name);
        let tag = exact.or_else(|| all.iter().find(|t| same_text(&t.name, name)));
        tag.cloned().ok_or_else(|| {
            let known: Vec<&str> = all.iter().map(|t| t.name.as_str()).collect();
            Fault::Other(format!(
                "unknown tag {} (`ytrack tag create {}` creates it); tags you can use:\n  {}",
                quoted(name),
                shell_arg(name),
                known.join("\n  ")
            ))
        })
    };
    names.iter().map(find).collect()
}

/// What is sent of an issue. Only what is set is written.
#[derive(Default)]
struct Change<'a> {
    /// The database ID of a new issue's project.
    project: Option<&'a str>,
    summary: Option<&'a str>,
    description: Option<String>,
    tags: &'a [Tag],
}

impl Change<'_> {
    /// The request's JSON, with Go's order of keys; "{}" when there is nothing to send.
    fn body(&self, path: &str, writes: &[Write]) -> Result<String> {
        let mut parts = vec![];
        let mut fields = String::new();
        for w in writes.iter().filter(|w| matches!(w.how, How::Rest(..))) {
            fields.push(if fields.is_empty() { '[' } else { ',' });
            w.json(&mut fields)
                .map_err(|why| Fault::Other(format!("encoding {path} request: {why}")))?;
        }
        if !fields.is_empty() {
            parts.push(format!("\"customFields\":{fields}]"));
        }
        if let Some(d) = &self.description {
            parts.push(format!("\"description\":{}", json_text(d)));
        }
        if let Some(id) = self.project {
            parts.push(format!("\"project\":{{\"id\":{}}}", json_text(id)));
        }
        if let Some(s) = self.summary {
            parts.push(format!("\"summary\":{}", json_text(s)));
        }
        if !self.tags.is_empty() {
            let ids = self.tags.iter().map(|t| tag_body(&t.id));
            let ids: Vec<String> = ids.collect();
            parts.push(format!("\"tags\":[{}]", ids.join(",")));
        }
        Ok(format!("{{{}}}", parts.join(",")))
    }
}

fn tag_body(id: &str) -> String {
    format!("{{\"id\":{}}}", json_text(id))
}

/// Reads the issue back and fails, naming the fields, when one does not hold what was written:
/// YouTrack can accept a write that a workflow or a permission then leaves unapplied.
fn check_applied(c: &Client, id: &str, writes: &[Write]) -> Result<()> {
    if writes.is_empty() {
        return Ok(());
    }
    let got = ask_issue(c, &issue_path(id), None, &["customFields".into()]).map_err(|f| {
        wrap(f, |why| {
            format!("reading {id} back to check its custom fields: {why}")
        })
    })?;
    let issue = issue_in(&got)?;
    let is_period = |w: &&Write| matches!(w.how, How::Period(_));
    let schedule = if writes.iter().any(|w| is_period(&w)) {
        work_schedule(c)
    } else {
        Schedule::default()
    };
    // Periods first, in the order they were set.
    let rest = writes.iter().filter(|w| !is_period(w));
    let missed: Vec<&str> = writes
        .iter()
        .filter(is_period)
        .chain(rest)
        .filter(|w| {
            let field = issue.field(&w.name);
            !field.is_some_and(|f| w.applied(&f.decode(), schedule))
        })
        .map(|w| w.name.as_str())
        .collect();
    if missed.is_empty() {
        return Ok(());
    }
    Err(Fault::Other(format!(
        "YouTrack accepted the change, but {} on {id} did not take the new value (a workflow or a permission can block it); check with `ytrack issue view {id}` or set it with `ytrack issue command {id} '<Name> <Value>'`",
        missed.join(", ")
    )))
}

/// The instance's work schedule, unknown to those who may not read it.
fn work_schedule(c: &Client) -> Schedule {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct Settings {
        #[serde(rename = "minutesADay", deserialize_with = "or_default")]
        minutes: i64,
        #[serde(rename = "daysAWeek", deserialize_with = "or_default")]
        days: i64,
    }
    let path = "/api/admin/timeTrackingSettings/workTimeSettings?fields=minutesADay,daysAWeek";
    let s: Settings = get(c, path, "work time settings").unwrap_or_default();
    Schedule {
        minutes_a_day: s.minutes,
        days_a_week: s.days,
    }
}

/// Sets the periods, each with a command; `failed` words the error of the one that fails.
fn apply_periods(
    c: &Client,
    id: &str,
    writes: &[Write],
    failed: impl Fn(&str, &str) -> String,
) -> Result<bool> {
    let mut any = false;
    for command in writes.iter().filter_map(Write::command) {
        let order = Order {
            ids: &[id],
            comment: "",
            silent: false,
        };
        order
            .apply(c, &command)
            .map_err(|f| wrap(f, |why| failed(&command, why)))?;
        any = true;
    }
    Ok(any)
}

/// The attributes the output needs.
fn attributes(json: Option<&Vec<String>>) -> Vec<String> {
    let mut attrs = ["idReadable", "summary"].map(String::from).to_vec();
    attrs.extend(json.into_iter().flatten().cloned());
    attrs
}

/// Prints the issue as --json asks, or its line; `said` is what happened to it.
fn show(
    app: &App,
    p: &Parsed,
    json: Option<&Vec<String>>,
    host: &Host,
    body: &[u8],
    said: impl Fn(&str) -> String,
) -> Result<()> {
    let issue = issue_in(body)?;
    let id = text(&issue.id_readable);
    if let Some(names) = json {
        let mut out = vec![];
        for (i, name) in names.iter().enumerate() {
            out.push(if i > 0 { b',' } else { b'{' });
            json_str(&mut out, name);
            out.push(b':');
            issue.export(name, host, &mut out);
        }
        out.extend(b"}\n");
        return write_json(&app.io, p, &out);
    }
    print_issue(host, id)?;
    if std::io::stderr().is_terminal() {
        let summary = sanitize(text(&issue.summary), true);
        done(app, &format!("{}: {summary}", said(id)));
    }
    Ok(())
}

pub fn create(app: &App, p: &Parsed) -> Result<()> {
    p.no_args()?;
    let json = json_fields(p)?;
    const UNDONE: &str = "the issue was not created";
    let mut description = Source::description(app, p, UNDONE)?;
    let assigns = assignments(p)?;
    let mut key = p.text("project").to_string();
    let mut summary = p.text("summary").to_string();
    let asks = app.io.can_prompt();
    if !asks && (key.is_empty() || summary.trim().is_empty()) {
        return usage("`--project` and `--summary` are required when not running interactively");
    }
    // Missing credentials fail before anything is asked.
    let (c, host) = app.client()?;
    if asks {
        let mut ask = prompt::terminal();
        while key.is_empty() {
            key = answered(ask.input("Project:", ""))?;
        }
        while summary.trim().is_empty() {
            summary = answered(ask.input("Summary:", ""))?;
        }
        if !description.given() {
            description.editor = answered(ask.confirm("Write a description in your editor?"))?;
        }
    }
    let project = find_project(&c, &key)?;
    let writes = encode(&c, &project, None, &assigns)?;
    let tags = resolve_tags(&c, p.list("tag"))?;
    let mut change = Change {
        project: Some(&project.id),
        summary: Some(summary.trim()),
        description: None,
        tags: &tags,
    };
    let mut draft = None;
    if description.given() {
        let text = description.read("")?;
        if description.editor {
            draft = Draft::keep(UNDONE, &text);
        }
        change.description = Some(text);
    }
    let attrs = attributes(json.as_ref());
    let path = format!("/api/issues?fields={}", super::projection(&attrs).0);
    let made = change.body(&path, &writes);
    let made = made.and_then(|body| ask_issue(&c, "/api/issues", Some(&body), &attrs));
    let mut made = Draft::settle(draft, made)?;
    let id = text(&issue_in(&made)?.id_readable).to_string();
    // The issue exists from here on, so its line is printed whatever fails next.
    let failed = |command: &str, why: &str| format!("created {id}, but `{command}` failed: {why}");
    let commands = match apply_periods(&c, &id, &writes, failed) {
        Ok(any) => any,
        Err(f) => {
            print_issue(&host, &id)?;
            return Err(f);
        }
    };
    if let Err(f) = check_applied(&c, &id, &writes) {
        print_issue(&host, &id)?;
        return Err(wrap(f, |why| format!("created {id}: {why}")));
    }
    if commands && json.is_some() {
        made = ask_issue(&c, &issue_path(&id), None, &attrs)?;
    }
    let said = |id: &str| format!("Created {id}");
    show(app, p, json.as_ref(), &host, &made, said)
}

/// The project of an issue, by its database ID and short name.
fn project_of(c: &Client, id: &str) -> Result<Project> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Holder {
        #[serde(deserialize_with = "or_default")]
        project: Project,
    }
    let path = format!("{}?fields=idReadable,project(id,shortName)", issue_path(id));
    let go = r#"struct { IDReadable string "json:\"idReadable\""; Project *struct { ID string "json:\"id\""; ShortName string "json:\"shortName\"" } "json:\"project\"" }"#;
    get(c, &path, go).map(|h: Holder| h.project)
}

pub fn edit(app: &App, p: &Parsed) -> Result<()> {
    p.exact_args(1, ONE_ISSUE)?;
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let id = &issue.id;
    const UNDONE: &str = "the issue was not changed";
    let description = Source::description(app, p, UNDONE)?;
    let summary = p.changed("summary").then(|| p.text("summary").trim());
    if summary == Some("") {
        return usage("the summary cannot be empty");
    }
    let assigns = assignments(p)?;
    let (add, remove) = (p.list("add-tag"), p.list("remove-tag"));
    if summary.is_none()
        && !description.given()
        && assigns.is_empty()
        && add.is_empty()
        && remove.is_empty()
    {
        return usage(
            "nothing to change: pass --summary, a description flag, --field, --assignee, --add-tag or --remove-tag",
        );
    }
    on_issue(app, &issue, true, |c, host| {
        let missing = |f: Fault| not_found(f, c, host, id);
        let mut writes = vec![];
        if !assigns.is_empty() {
            let project = project_of(c, id).map_err(missing)?;
            writes = encode(c, &project, Some(id), &assigns)?;
        }
        let rest = writes.iter().filter(|w| matches!(w.how, How::Rest(..)));
        let periods = writes.iter().filter(|w| matches!(w.how, How::Period(_)));
        let mut changed: Vec<String> = rest.chain(periods).map(|w| w.name.clone()).collect();
        let (add, remove) = (resolve_tags(c, add)?, resolve_tags(c, remove)?);
        let mut change = Change {
            summary,
            ..Change::default()
        };
        if summary.is_some() {
            changed.push("summary".into());
        }
        let mut draft = None;
        if description.given() {
            let mut initial = String::new();
            if description.editor {
                let got = ask_issue(c, &issue_path(id), None, &["description".into()])
                    .map_err(missing)?;
                initial = text(&issue_in(&got)?.description).into();
            }
            let text = description.read(&initial)?;
            if description.editor {
                draft = Draft::keep(UNDONE, &text);
            }
            change.description = Some(text);
            changed.push("description".into());
        }
        let attrs = attributes(json.as_ref());
        let mut latest = None;
        let to = issue_path(id);
        let path = format!("{to}?fields={}", super::projection(&attrs).0);
        let sent = change.body(&path, &writes).and_then(|body| {
            if body != "{}" {
                latest = Some(ask_issue(c, &to, Some(&body), &attrs).map_err(missing)?);
            }
            Ok(())
        });
        Draft::settle(draft, sent)?;
        for t in &add {
            let path = format!("{to}/tags?fields=id");
            send(c, "POST", &path, Some(&tag_body(&t.id))).map_err(missing)?;
            changed.push(format!("+{}", t.name));
            latest = None;
        }
        for t in &remove {
            let path = format!("{to}/tags/{}", escape_segment(&t.id));
            send(c, "DELETE", &path, None).map_err(|f| {
                let tag = quoted(&t.name);
                wrap(f, |why| format!("removing tag {tag} from {id}: {why}"))
            })?;
            changed.push(format!("-{}", t.name));
            latest = None;
        }
        let failed = |command: &str, why: &str| format!("`{command}` failed on {id}: {why}");
        if apply_periods(c, id, &writes, failed)? {
            latest = None;
        }
        check_applied(c, id, &writes)?;
        let latest = match latest {
            Some(body) => body,
            None => ask_issue(c, &to, None, &attrs).map_err(missing)?,
        };
        let changed = sanitize(&changed.join(", "), true);
        let said = |id: &str| format!("Updated {id} ({changed})");
        show(app, p, json.as_ref(), host, &latest, said)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_change_it_sends_only_what_is_set_in_gos_order() {
        let tags = [Tag {
            id: "6-1".into(),
            name: "backend".into(),
        }];
        let change = Change {
            project: Some("0-12"),
            summary: Some("a <b>"),
            description: Some(String::new()),
            tags: &tags,
        };
        assert_eq!(
            change.body("/p", &[]).unwrap(),
            r#"{"description":"","project":{"id":"0-12"},"summary":"a \u003cb\u003e","tags":[{"id":"6-1"}]}"#
        );
        assert_eq!(Change::default().body("/p", &[]).unwrap(), "{}");
    }
}
