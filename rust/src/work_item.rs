//! `ytrack work-item`: time spent on issues.

mod report;

use std::io::IsTerminal;

use serde::Deserialize;

use crate::auth::{answered, done};
use crate::config::{App, Config, Host, env};
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::fold::same_text;
use crate::http::{Client, escape_segment, now_ms};
use crate::issue::model::{Named, User, json_list};
use crate::issue::{Ref, issue_url, not_found, not_found_as, parse_ref};
use crate::jq;
use crate::lookup::{all, json_object, within};
use crate::output::{Style, Table, json_fields, json_str, paint, print, rfc3339, write_json};
use crate::prompt;
use crate::worktime::{
    day_ms, format_minutes, parse_day, parse_duration, plain_period, work_date, zone,
};

/// Runs the command at `path`.
pub fn run(app: &App, path: &str, p: &Parsed) -> Result<()> {
    match path {
        "work-item add" => add(app, p),
        "work-item delete" => delete(app, p),
        "work-item edit" => edit(app, p),
        "work-item list" => list(app, p),
        _ => report::run(app, p),
    }
}

const FIELDS: &str = "id,date,duration(minutes,presentation),author(login,fullName),type(id,name),text,issue(idReadable)";

/// The --json fields, sorted.
const ATTRS: [&str; 8] = [
    "author", "date", "duration", "id", "issue", "text", "type", "url",
];

const ONE_ISSUE: &str = "expected one issue ID or URL, e.g. APP-123";
const ISSUE_AND_ITEM: &str = "expected an issue ID or URL and a work item ID, e.g. APP-123 115-3";

#[derive(Deserialize, Default)]
#[serde(default)]
struct Duration {
    minutes: Option<i64>,
    presentation: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct IssueId {
    id_readable: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WorkItem {
    id: Option<String>,
    /// Midnight UTC of the day.
    date: Option<i64>,
    duration: Option<Duration>,
    author: Option<User>,
    #[serde(rename = "type")]
    kind: Option<Named>,
    text: Option<String>,
    issue: Option<IssueId>,
}

fn day_of(ms: i64) -> String {
    let time = rfc3339(ms);
    time.split('T').next().unwrap_or_default().into()
}

impl WorkItem {
    fn id(&self) -> &str {
        self.id.as_deref().unwrap_or_default()
    }

    fn day(&self) -> String {
        self.date.map(day_of).unwrap_or_default()
    }

    fn minutes(&self) -> i64 {
        self.duration.as_ref().and_then(|d| d.minutes).unwrap_or(0)
    }

    /// The duration's text, or its hours and minutes when YouTrack sent none.
    fn presentation(&self) -> String {
        let shown = self
            .duration
            .as_ref()
            .and_then(|d| d.presentation.as_deref());
        shown.filter(|s| !s.is_empty()).map_or_else(
            || format_minutes(self.minutes()),
            |s| plain_period("", s, self.minutes()),
        )
    }

    fn login(&self) -> &str {
        let login = self.author.as_ref().and_then(|a| a.login.as_deref());
        login.unwrap_or_default()
    }

    fn kind(&self) -> &str {
        let name = self.kind.as_ref().and_then(|k| k.name.as_deref());
        name.unwrap_or_default()
    }

    fn text(&self) -> &str {
        self.text.as_deref().unwrap_or_default()
    }

    /// The issue it belongs to, "" when YouTrack did not say.
    fn owner(&self) -> &str {
        let id = self.issue.as_ref().and_then(|i| i.id_readable.as_deref());
        id.unwrap_or_default()
    }

    fn issue<'a>(&'a self, named: &'a str) -> &'a str {
        Some(self.owner())
            .filter(|o| !o.is_empty())
            .unwrap_or(named)
    }

    /// Writes these attributes as JSON; `named` is the issue as the user named it.
    fn export<S: AsRef<str>>(&self, names: &[S], host: &Host, named: &str, out: &mut Vec<u8>) {
        json_object(out, names, |out, name| match name {
            "id" => json_str(out, self.id()),
            "date" => json_str(out, &self.day()),
            "duration" => {
                let minutes = self.minutes();
                out.extend(format!("{{\"minutes\":{minutes},\"presentation\":").as_bytes());
                json_str(out, &self.presentation());
                out.push(b'}');
            }
            "author" => match &self.author {
                Some(a) => a.export(out),
                None => out.extend(b"null"),
            },
            "type" if self.kind().is_empty() => out.extend(b"null"),
            "type" => json_str(out, self.kind()),
            "text" => json_str(out, self.text()),
            "issue" => json_str(out, self.issue(named)),
            _ => json_str(out, &issue_url(host, self.issue(named))),
        });
    }
}

fn as_usage(f: Fault) -> Fault {
    Fault::Usage {
        msg: f.message().into(),
        suggest: vec![],
    }
}

fn item_id(arg: &str) -> Result<&str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match arg.split_once('-') {
        Some((a, b)) if digits(a) && digits(b) => Ok(arg),
        _ => usage(format!(
            "invalid work item ID {}: expected an ID such as 115-3 (see `ytrack work-item list`)",
            quoted(arg)
        )),
    }
}

/// --since and --until in milliseconds, both days included.
struct Range {
    since: Option<i64>,
    until: Option<i64>,
}

impl Range {
    fn new(p: &Parsed) -> Result<Range> {
        let day = |name: &str| match p.text(name) {
            "" => Ok(None),
            text => match parse_day(text) {
                Some(d) => Ok(Some(day_ms(d))),
                None => usage(format!("invalid --{name} {}: use YYYY-MM-DD", quoted(text))),
            },
        };
        let (since, until) = (day("since")?, day("until")?);
        if since.zip(until).is_some_and(|(s, u)| u < s) {
            return usage(format!(
                "--until {} is before --since {}",
                p.text("until"),
                p.text("since")
            ));
        }
        Ok(Range { since, until })
    }

    /// An item without a date is before every day.
    fn has(&self, date: Option<i64>) -> bool {
        let day = date.map_or(i64::MIN, |ms| ms.div_euclid(86_400_000) * 86_400_000);
        self.since.is_none_or(|s| day >= s) && self.until.is_none_or(|u| day <= u)
    }
}

/// --date as YouTrack stores it.
fn date_ms(raw: &str) -> Result<i64> {
    if !matches!(raw, "" | "auto") {
        let day = work_date(raw, 0, &jiff::tz::TimeZone::UTC).map_err(as_usage)?;
        return Ok(day_ms(day));
    }
    work_date(raw, now_ms(), &zone(&Config::load()?)?).map(day_ms)
}

/// The login of the account: the one saved with the stored token, else YouTrack is asked.
fn current_login(c: &Client, host: &Host) -> Result<String> {
    if env("YTRACK_TOKEN").is_empty()
        && let Ok(config) = Config::load()
        && let Some(entry) = config.host(&host.key).filter(|e| !e.user.is_empty())
    {
        return Ok(entry.user.clone());
    }
    let me = c.json::<Option<User>>("GET", "/api/users/me?fields=login,fullName", None)?;
    Ok(me.and_then(|u| u.login).unwrap_or_default())
}

/// Runs `run` on the issue's host. Unlike the commands that change an issue, these may use a host
/// that is not logged in, as in the Go build.
fn on_issue<T>(
    app: &App,
    issue: &Ref,
    write: bool,
    run: impl FnMut(&Client, &Host) -> Result<T>,
) -> Result<T> {
    let c = Config::load()?;
    let service_url = issue.picks(app, &c, false)?;
    app.with_issue_host_in(&c, &issue.id, service_url, write, run)
}

fn items_path(issue: &str) -> String {
    format!(
        "/api/issues/{}/timeTracking/workItems",
        escape_segment(issue)
    )
}

fn item_path(issue: &str, item: &str) -> String {
    format!("{}/{}", items_path(issue), escape_segment(item))
}

fn item_not_found(f: Fault, c: &Client, host: &Host, issue: &str, item: &str) -> Fault {
    let key = &host.key;
    let msg =
        format!("work item {item} not found on issue {issue} on {key} (or you cannot see it)");
    not_found_as(f, c, &msg)
}

/// An issue as YouTrack resolved its name, and its project.
struct Issue {
    id: String,
    project_id: String,
    short_name: String,
}

fn read_issue(c: &Client, host: &Host, named: &str) -> Result<Issue> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Project {
        id: Option<String>,
        short_name: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wire {
        id_readable: Option<String>,
        project: Option<Project>,
    }
    let id = escape_segment(named);
    let path = format!("/api/issues/{id}?fields=idReadable,project(id,shortName)");
    let wire = c.json::<Option<Wire>>("GET", &path, None);
    let wire = wire.map_err(|f| not_found(f, c, host, named))?;
    let (id, project) = wire.map_or((None, None), |w| (w.id_readable, w.project));
    let (project_id, short_name) = project.map_or((None, None), |p| (p.id, p.short_name));
    Ok(Issue {
        id: id.unwrap_or_default(),
        project_id: project_id.unwrap_or_default(),
        short_name: short_name.unwrap_or_default(),
    })
}

/// Reads a work item and checks that it belongs to `issue`: item IDs are global, so the issue in
/// the URL does not scope a change.
fn read_item(c: &Client, host: &Host, issue: &Issue, named: &str, item: &str) -> Result<WorkItem> {
    let path = format!("{}?fields={FIELDS}", item_path(named, item));
    let found = c.json::<Option<WorkItem>>("GET", &path, None);
    let found = found
        .map_err(|f| item_not_found(f, c, host, named, item))?
        .unwrap_or_default();
    match found.owner() {
        "" => {}
        owner if owner == issue.id => return Ok(found),
        _ => {}
    }
    Err(Fault::Other(format!(
        "work item {item} belongs to {}, not {}; nothing was changed",
        found.issue("an unknown issue"),
        issue.id
    )))
}

/// The ID of the work item type `name` in the issue's project. An exact name wins, then an ID,
/// which is the same in every language, then a name in any case.
fn type_id(c: &Client, issue: &Issue, name: &str) -> Result<String> {
    #[derive(Deserialize)]
    struct Kind {
        id: Option<String>,
        name: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Settings {
        enabled: Option<bool>,
        work_item_types: Option<Vec<Kind>>,
    }
    let project = match issue.short_name.as_str() {
        "" => &issue.project_id,
        short => short,
    };
    let path = format!(
        "/api/admin/projects/{}/timeTrackingSettings?fields=enabled,workItemTypes(id,name)",
        escape_segment(&issue.project_id)
    );
    let settings = c.json::<Option<Settings>>("GET", &path, None);
    let settings = settings.map_err(|f| match f {
        Fault::Api { status: 403, .. } => within(
            &format!("cannot read the work item types of project {project}"),
            f,
        ),
        f => f,
    })?;
    let (enabled, kinds) = settings.map_or((None, None), |s| (s.enabled, s.work_item_types));
    if enabled != Some(true) {
        return Err(Fault::Other(format!(
            "time tracking is not enabled in project {project}"
        )));
    }
    let kinds: Vec<(String, String)> = kinds
        .into_iter()
        .flatten()
        .map(|k| (k.id.unwrap_or_default(), k.name.unwrap_or_default()))
        .collect();
    let found = kinds
        .iter()
        .find(|(_, n)| n == name)
        .or_else(|| kinds.iter().find(|(id, _)| id == name))
        .or_else(|| {
            let same = |(id, n): &&(String, String)| !id.is_empty() && same_text(n, name);
            kinds.iter().find(same)
        });
    if let Some((id, _)) = found {
        return Ok(id.clone());
    }
    let shown = quoted(name);
    if kinds.is_empty() {
        return usage(format!(
            "unknown work item type {shown}: project {project} has no work item types"
        ));
    }
    let valid: Vec<String> = kinds.iter().map(|(id, n)| format!("{n} ({id})")).collect();
    usage(format!(
        "unknown work item type {shown} in project {project}; valid types (name or id):\n  {}",
        valid.join("\n  ")
    ))
}

/// What a request sets on a work item; None leaves it as it is.
#[derive(Default)]
struct Change<'a> {
    minutes: Option<i64>,
    date: Option<i64>,
    text: Option<&'a str>,
    kind: Option<String>,
}

impl Change<'_> {
    /// The members in the order Go writes them.
    fn body(&self) -> String {
        let mut parts = vec![];
        if let Some(date) = self.date {
            parts.push(format!("\"date\":{date}"));
        }
        if let Some(minutes) = self.minutes {
            parts.push(format!("\"duration\":{{\"minutes\":{minutes}}}"));
        }
        if let Some(text) = self.text {
            let mut part = String::from("\"text\":");
            jq::quote(&mut part, text, jq::Escape::Html);
            parts.push(part);
        }
        // An empty ID is not sent.
        if let Some(id) = self.kind.as_deref().filter(|id| !id.is_empty()) {
            let mut part = String::from("\"type\":{\"id\":");
            jq::quote(&mut part, id, jq::Escape::Html);
            parts.push(part + "}");
        }
        format!("{{{}}}", parts.join(","))
    }

    fn send(&self, c: &Client, path: &str) -> Result<WorkItem> {
        let path = format!("{path}?fields={FIELDS}");
        let item = c.json::<Option<WorkItem>>("POST", &path, Some(&self.body()))?;
        Ok(item.unwrap_or_default())
    }
}

/// Prints a changed item: as JSON, or its ID and, on a terminal, what `said` says of it.
fn show(
    app: &App,
    p: &Parsed,
    json: Option<&[String]>,
    item: &WorkItem,
    (host, named): (&Host, &str),
    said: impl Fn() -> String,
) -> Result<()> {
    if let Some(names) = json {
        let mut out = vec![];
        item.export(names, host, named, &mut out);
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    print(format!("{}\n", item.id()).as_bytes())?;
    if std::io::stderr().is_terminal() {
        done(app, &said());
    }
    Ok(())
}

fn add(app: &App, p: &Parsed) -> Result<()> {
    p.exact_args(1, ONE_ISSUE)?;
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    if !p.changed("duration") {
        return usage("`--duration` is required, e.g. --duration 1h30m");
    }
    let minutes = parse_duration(p.text("duration")).map_err(as_usage)?;
    let text = match (p.changed("text"), p.on("meeting")) {
        (true, _) => Some(p.text("text")),
        (false, true) => Some("Meetings"),
        _ => None,
    };
    let date = match date_ms(p.text("date")) {
        Ok(date) => date,
        Err(f) => {
            // Go settles the host first, which may fail by itself or say which one it uses.
            let c = Config::load()?;
            let service_url = issue.picks(app, &c, false)?;
            if c.host_keys().len() > 1 {
                let _ = app.with_issue_host_in(&c, &issue.id, service_url, true, |_, _| Ok(()));
            }
            return Err(f);
        }
    };
    let named = &issue.id;
    on_issue(app, &issue, true, |c, host| {
        let mut change = Change {
            minutes: Some(minutes),
            date: Some(date),
            text,
            kind: None,
        };
        if !p.text("type").is_empty() {
            change.kind = Some(type_id(c, &read_issue(c, host, named)?, p.text("type"))?);
        }
        let item = change.send(c, &items_path(named));
        let item = item.map_err(|f| not_found(f, c, host, named))?;
        show(app, p, json.as_deref(), &item, (host, named), || {
            let on = item.issue(named);
            format!(
                "Logged {} on {on} for {}: {}",
                item.presentation(),
                item.day(),
                issue_url(host, on)
            )
        })
    })
}

fn edit(app: &App, p: &Parsed) -> Result<()> {
    p.exact_args(2, ISSUE_AND_ITEM)?;
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let id = item_id(&p.args[1])?;
    if !["duration", "date", "text", "type"]
        .iter()
        .any(|f| p.changed(f))
    {
        return usage("nothing to change: pass `--duration`, `--date`, `--text` or `--type`");
    }
    let mut change = Change::default();
    if p.changed("duration") {
        change.minutes = Some(parse_duration(p.text("duration")).map_err(as_usage)?);
    }
    if p.changed("text") {
        change.text = Some(p.text("text"));
    }
    if p.changed("type") && p.text("type").is_empty() {
        return usage("`--type` needs a work item type name or id");
    }
    if p.changed("date") {
        if p.text("date").is_empty() {
            return usage("`--date` needs auto or a YYYY-MM-DD day");
        }
        if !issue.service_url.is_empty() {
            issue.picks(app, &Config::load()?, false)?;
        }
        change.date = Some(date_ms(p.text("date"))?);
    }
    let named = &issue.id;
    on_issue(app, &issue, true, |c, host| {
        let found = read_issue(c, host, named)?;
        read_item(c, host, &found, named, id)?;
        if p.changed("type") {
            change.kind = Some(type_id(c, &found, p.text("type"))?);
        }
        let item = change.send(c, &item_path(named, id));
        let item = item.map_err(|f| item_not_found(f, c, host, named, id))?;
        show(app, p, json.as_deref(), &item, (host, named), || {
            format!(
                "Updated work item {} on {}: {} on {}",
                item.id(),
                item.issue(named),
                item.presentation(),
                item.day()
            )
        })
    })
}

fn delete(app: &App, p: &Parsed) -> Result<()> {
    p.exact_args(2, ISSUE_AND_ITEM)?;
    let issue = parse_ref(&p.args[0])?;
    let id = item_id(&p.args[1])?;
    if !p.on("yes") && !app.io.can_prompt() {
        return usage("`--yes` is required to delete a work item when not running interactively");
    }
    let named = &issue.id;
    on_issue(app, &issue, true, |c, host| {
        // Also with --yes: the item must belong to the issue named.
        let found = read_issue(c, host, named)?;
        let item = read_item(c, host, &found, named, id)?;
        if !p.on("yes") {
            let author = match &item.author {
                Some(_) => format!(" by {}", item.login()),
                None => String::new(),
            };
            let question = format!(
                "Delete work item {} on {}: {} on {}{author}, {}?",
                item.id(),
                item.issue(named),
                item.presentation(),
                item.day(),
                quoted(item.text())
            );
            if !answered(prompt::terminal().confirm(&question))? {
                return Err(Fault::Cancelled);
            }
        }
        c.call("DELETE", &item_path(named, id), None)
            .map_err(|f| item_not_found(f, c, host, named, id))?;
        if std::io::stderr().is_terminal() {
            done(app, &format!("Deleted work item {id} from {named}"));
        }
        Ok(())
    })
}

fn list(app: &App, p: &Parsed) -> Result<()> {
    p.exact_args(1, ONE_ISSUE)?;
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let range = Range::new(p)?;
    let named = &issue.id;
    on_issue(app, &issue, false, |c, host| {
        let mut author = p.text("author").to_string();
        if author.trim().eq_ignore_ascii_case("me") {
            author = current_login(c, host)?;
        }
        let path = format!("{}?fields={FIELDS}", items_path(named));
        let mut items: Vec<WorkItem> = all(c, &path).map_err(|f| not_found(f, c, host, named))?;
        let by = |i: &WorkItem| author.is_empty() || (i.author.is_some() && i.login() == author);
        items.retain(|i| by(i) && range.has(i.date));
        if let Some(names) = &json {
            let mut out = vec![];
            json_list(&mut out, &items, |out, i| i.export(names, host, named, out));
            out.push(b'\n');
            return write_json(&app.io, p, &out);
        }
        if items.is_empty() {
            eprintln!("no work items on {named} match");
            return Ok(());
        }
        let columns = ["id", "date", "duration", "author", "type", "text"];
        let mut t = Table::new(&app.io, &columns);
        for i in &items {
            t.cell(i.id(), Style::Dim);
            t.cell(&i.day(), Style::Accent);
            t.cell(&i.presentation(), Style::Bold);
            t.cell(i.login(), Style::Plain);
            t.cell(i.kind(), Style::Dim);
            t.cell(i.text(), Style::Plain);
        }
        print(&t.render())?;
        if app.io.out_tty {
            let total = format_minutes(items.iter().map(WorkItem::minutes).sum());
            let total = paint(app.io.err_color, Style::Bold, &total);
            eprintln!("\n{} work items, {total} in total", items.len());
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_change_it_sends_only_what_is_set_in_go_s_order() {
        assert_eq!(Change::default().body(), "{}");
        let change = Change {
            minutes: Some(90),
            date: Some(0),
            text: Some("a <b> & \"c\"\n"),
            kind: Some("117-1".into()),
        };
        let want = r#"{"date":0,"duration":{"minutes":90},"text":"a \u003cb\u003e \u0026 \"c\"\n","type":{"id":"117-1"}}"#;
        assert_eq!(change.body(), want);
    }

    #[test]
    fn given_a_range_an_item_counts_by_its_utc_day() {
        let day = 86_400_000;
        let range = Range {
            since: Some(day),
            until: Some(2 * day),
        };
        assert!(range.has(Some(day)) && range.has(Some(3 * day - 1)));
        assert!(!range.has(Some(day - 1)) && !range.has(Some(3 * day)) && !range.has(None));
    }
}
