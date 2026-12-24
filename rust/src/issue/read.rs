//! Reading issues, and their comments and attachments.

mod comment;
mod files;
mod upload;

use std::io::IsTerminal;
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

use self::comment::{Comment, comments_of, export_all};
use self::files::attachments_of;
use super::keywords::search_query;
use super::list::assist_hint;
use super::model::{Issue, Named, User, json_list, json_object, json_time, json_user, projection};
use super::write::link::activity_phrases;
use super::{Ref, issue_url, not_found, on_issue, parse_ref};
use crate::auth::browse;
use crate::config::{App, Config, Host};
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::{Client, decode, escape, escape_segment, now_ms};
use crate::jq::{Escape, quote};
use crate::output::{
    Style, Table, json_fields, json_str, paint, print, priority_style, rfc3339, sanitize,
    state_style, time_ago, write_json,
};
use crate::worktime::plain_period;

const ONE_ISSUE: &str = "expected one issue ID or URL, e.g. APP-123";

/// Runs the command at `path`.
pub fn run(app: &App, path: &str, p: &Parsed) -> Result<()> {
    match path {
        "issue view" => view(app, p),
        "issue count" => count(app, p),
        "issue activities" => activities(app, p),
        "issue watchers" => watchers(app, p),
        "issue attach" => files::attach(app, p),
        "issue attachments" => files::attachments(app, p),
        "issue download" => files::download(app, p),
        _ => comment::run(app, path, p),
    }
}

/// Runs a change with a client for the host that owns the issue, which is looked up first. Unlike
/// `issue edit`, a URL may name a host that is not logged in: as in Go, only its missing token stops
/// these commands.
fn on_own_issue<T>(
    app: &App,
    issue: &Ref,
    run: impl FnMut(&Client, &Host) -> Result<T>,
) -> Result<T> {
    let c = Config::load()?;
    let service_url = issue.picks(app, &c, false)?;
    app.with_issue_host_in(&c, &issue.id, service_url, true, run)
}

fn issue_path(id: &str) -> String {
    format!("/api/issues/{}", escape_segment(id))
}

/// The items of a collection; see `Client::pages`.
fn pages<T: DeserializeOwned>(c: &Client, path: &str, skip: usize, limit: usize) -> Result<Vec<T>> {
    let mut all = vec![];
    c.pages(path, skip, limit, |path, body, wanted| {
        let page: Option<Vec<T>> = decode(path, body, &mut vec![])?;
        let page = page.unwrap_or_default();
        let n = page.len();
        all.extend(page.into_iter().take(wanted));
        Ok(n)
    })?;
    Ok(all)
}

/// The login of who wrote something, "" when unknown.
fn written(user: Option<&User>) -> &str {
    user.and_then(|u| u.login.as_deref()).unwrap_or_default()
}

/// Reports a change on a terminal; a script has the exit code.
fn done(app: &App, said: &str) {
    if std::io::stderr().is_terminal() {
        eprintln!("{} {said}", paint(app.io.err_color, Style::Green, "✓"));
    }
}

/// --comments: alone it shows the latest --comments-limit comments, with a number that many.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    No,
    Limit,
    Number(usize),
}

/// A whole number as Go's strconv.Atoi reads it.
fn number(s: &str) -> Option<i64> {
    s.parse().ok()
}

fn shown(value: &str) -> Shown {
    match number(value) {
        // Checked when the flags were parsed.
        Some(n) => Shown::Number(usize::try_from(n).unwrap_or(0)),
        None if value.starts_with(['t', 'T']) => Shown::Limit,
        None => Shown::No,
    }
}

/// The issue argument and what --comments shows. `--comments 12` leaves 12 as an argument, before
/// or after the issue, since the flag takes a value only with "=".
fn view_args(p: &Parsed) -> Result<(&str, Shown)> {
    let show = shown(p.text("comments"));
    if let [a, b] = &p.args[..]
        && p.changed("comments")
        && !matches!(show, Shown::Number(_))
        && number(a).is_some() != number(b).is_some()
    {
        let (id, n) = if number(a).is_some() { (b, a) } else { (a, b) };
        return match number(n).and_then(|n| usize::try_from(n).ok()) {
            Some(n) => Ok((id, Shown::Number(n))),
            None => usage(format!(
                "invalid --comments {n}: use a number of comments, 0 or more"
            )),
        };
    }
    p.exact_args(1, ONE_ISSUE)?;
    Ok((&p.args[0], show))
}

fn view(app: &App, p: &Parsed) -> Result<()> {
    let (id, show) = view_args(p)?;
    let json = json_fields(p)?;
    let issue = parse_ref(id)?;
    let mut limited = p.changed("comments-limit");
    let Some(mut limit) = usize::try_from(p.int("comments-limit"))
        .ok()
        .filter(|n| *n > 0)
    else {
        return usage(format!(
            "invalid --comments-limit {}: use a positive number",
            p.int("comments-limit")
        ));
    };
    if let Shown::Number(n) = show {
        if limited {
            return usage("use either --comments N or --comments-limit, not both");
        }
        (limit, limited) = (n, true);
    }
    if p.on("web") {
        if json.is_some() || p.changed("comments") {
            return usage("cannot use `--web` with `--json` or `--comments`");
        }
        return open_web(app, &issue);
    }
    on_issue(app, &issue, false, |c, host| {
        let id = &issue.id;
        if let Some(names) = &json {
            let limit = limited.then_some(limit);
            return view_json(app, p, c, host, id, names, limit);
        }
        let names = [
            "idReadable",
            "summary",
            "description",
            "project",
            "reporter",
            "created",
            "updated",
            "resolved",
            "tags",
            "customFields",
            "commentsCount",
        ];
        with_issue(c, host, id, &names.map(String::from), |issue| {
            let total = issue.comment_total();
            let show = show != Shown::No && limit > 0;
            let comments = if show && total > 0 {
                comments_of(c, id, total.saturating_sub(limit), limit)?
            } else {
                vec![]
            };
            let text = view_text(app, host, issue, show.then_some(&comments[..]));
            print(text.as_bytes())
        })
    })
}

/// Reads an issue and hands it to `run`.
fn with_issue<T>(
    c: &Client,
    host: &Host,
    id: &str,
    attrs: &[String],
    run: impl FnOnce(&Issue) -> Result<T>,
) -> Result<T> {
    let path = format!("{}?fields={}", issue_path(id), projection(attrs).0);
    let body = c
        .call("GET", &path, None)
        .map_err(|f| not_found(f, c, host, id))?;
    let mut mended = vec![];
    run(&decode(&path, &body, &mut mended)?)
}

fn open_web(app: &App, issue: &Ref) -> Result<()> {
    let c = Config::load()?;
    let service_url = match issue.picks(app, &c, false) {
        // The only such fault of a read is the refusal to send a token, and this sends none.
        Err(Fault::Other(_)) => &issue.service_url,
        picked => picked?,
    };
    let (host, _) = app.resolve_host(&c, service_url)?;
    let url = issue_url(&host, &issue.id);
    if std::io::stderr().is_terminal() {
        eprintln!("Opening {url} in your browser.");
    }
    browse(&c, &url).map_err(Fault::Other)
}

/// Writes the fields `names` of an issue; its comments are all, or the latest `limit`.
fn view_json(
    app: &App,
    p: &Parsed,
    c: &Client,
    host: &Host,
    id: &str,
    names: &[String],
    limit: Option<usize>,
) -> Result<()> {
    let with_comments = names.iter().any(|n| n == "comments");
    let mut attrs = names.to_vec();
    if with_comments {
        // For the comments' addresses.
        attrs.push("idReadable".into());
        if limit.is_some_and(|n| n > 0) {
            attrs.push("commentsCount".into());
        }
    }
    with_issue(c, host, id, &attrs, |issue| {
        let (mut comments, mut files) = (vec![], vec![]);
        if with_comments && limit != Some(0) {
            let total = issue.comment_total();
            let skip = limit.map_or(0, |n| total.saturating_sub(n));
            comments = comments_of(c, id, skip, limit.unwrap_or(0))?;
            files = attachments_of(c, id)?;
        }
        let mut out = vec![];
        let own = issue.id_readable.as_deref().unwrap_or_default();
        json_object(&mut out, names, |out, name| {
            if name == "comments" {
                export_all(out, &comments, host, own, &files);
            } else {
                issue.export(name, host, out);
            }
        });
        out.push(b'\n');
        write_json(&app.io, p, &out)
    })
}

/// "John Doe (jdoe)", or only the login when that is all there is.
fn full_name(user: Option<&User>) -> String {
    let login = written(user);
    match user.and_then(|u| u.full_name.as_deref()) {
        Some(name) if !name.is_empty() && name != login => format!("{name} ({login})"),
        _ => login.into(),
    }
}

/// The issue for people; `comments` are None when they were not asked for.
fn view_text(app: &App, host: &Host, issue: &Issue, comments: Option<&[Comment]>) -> String {
    let color = app.io.color;
    let now = now_ms();
    let at = |ms: Option<i64>| match ms {
        Some(ms) if app.io.out_tty => time_ago(now, ms),
        Some(ms) => rfc3339(ms),
        None => String::new(),
    };
    let or_empty = |s: &Option<String>| s.clone().unwrap_or_default();
    let id = or_empty(&issue.id_readable);
    let mut out = format!(
        "{}: {}\n",
        paint(color, Style::Accent, &sanitize(&id, true)),
        paint(
            color,
            Style::Bold,
            &sanitize(&or_empty(&issue.summary), true)
        )
    );
    let mut line = |key: &str, value: &str, style: Style| {
        if value.is_empty() {
            return;
        }
        let label = format!("{}:", sanitize(key, true));
        let pad = 11usize.saturating_sub(label.chars().count());
        out += &format!(
            "{}{:pad$} {}\n",
            paint(color, Style::Dim, &label),
            "",
            paint(color, style, &sanitize(value, true))
        );
    };
    if let Some(p) = &issue.project {
        let (short, name) = (or_empty(&p.short_name), or_empty(&p.name));
        let whole = if name.is_empty() || name == short {
            short
        } else {
            format!("{short} ({name})")
        };
        line("Project", &whole, Style::Plain);
    }
    line(
        "Reporter",
        &full_name(issue.reporter.as_ref()),
        Style::Plain,
    );
    line("Created", &at(issue.created), Style::Plain);
    line("Updated", &at(issue.updated), Style::Plain);
    line("Resolved", &at(issue.resolved), Style::Plain);
    let tags: Vec<&str> = issue
        .tags
        .iter()
        .flatten()
        .map(|t| t.name.as_deref().unwrap_or_default())
        .collect();
    line("Tags", &tags.join(", "), Style::Plain);
    for field in issue.custom_fields.iter().flatten() {
        let text = field.text();
        match field.name.as_str() {
            "Assignee" => line(
                "Assignee",
                &full_name(issue.assignee().as_ref()),
                Style::Plain,
            ),
            "State" => line(
                "State",
                &text,
                state_style(&sanitize(&text, true), issue.resolved.is_some()),
            ),
            "Priority" => line("Priority", &text, priority_style(&sanitize(&text, true))),
            name => line(name, &text, Style::Plain),
        }
    }
    let description = sanitize(&or_empty(&issue.description), false);
    let description = match description.trim() {
        "" => "No description provided.",
        d => d,
    };
    out += &format!("\n{description}\n\n");
    let total = issue.comment_total();
    match comments {
        Some([]) => out += "No comments.\n",
        Some(comments) => {
            let title = format!("Comments (latest {} of {total}):", comments.len());
            out += &paint(color, Style::Bold, &title);
            out.push('\n');
            for c in comments {
                let author = sanitize(&full_name(c.author.as_ref()), true);
                out += &format!(
                    "\n{} • {}\n",
                    paint(color, Style::Bold, &author),
                    paint(color, Style::Dim, &at(c.created))
                );
                let text = sanitize(c.text(), false);
                let text = text.trim();
                if !text.is_empty() {
                    out += &format!("  {}", text.replace('\n', "\n  "));
                }
                out.push('\n');
            }
            out.push('\n');
        }
        None if total > 0 => {
            let s = if total == 1 { "" } else { "s" };
            out += &format!("{total} comment{s}; use --comments to view them.\n");
        }
        None => {}
    }
    out + &format!(
        "{} {}\n",
        paint(color, Style::Dim, "View this issue on YouTrack:"),
        issue_url(host, &id)
    )
}

fn count(app: &App, p: &Parsed) -> Result<()> {
    if p.args.len() > 1 {
        return Err(Fault::Other(format!(
            "accepts at most 1 arg(s), received {}",
            p.args.len()
        )));
    }
    let json = json_fields(p)?;
    let query = p.args.first().map_or(String::new(), |q| search_query(q));
    let (c, _) = app.client()?;
    let n = count_issues(&c, &query).map_err(|f| assist_hint(f, &query))?;
    let Some(names) = json else {
        return print(format!("{n}\n").as_bytes());
    };
    let mut out = vec![];
    json_object(&mut out, &names, |out, name| match name {
        "query" => json_str(out, &query),
        _ => out.extend(n.to_string().as_bytes()),
    });
    out.push(b'\n');
    write_json(&app.io, p, &out)
}

/// The number of issues that match. YouTrack answers -1 while it counts, so it is asked again, a
/// little later each time, for up to a minute.
fn count_issues(c: &Client, query: &str) -> Result<i64> {
    #[derive(Deserialize)]
    struct Count {
        count: Option<i64>,
    }
    let mut body = String::from("{\"query\":");
    quote(&mut body, query, Escape::Html);
    body.push('}');
    let until = Instant::now() + Duration::from_secs(60);
    let mut wait = Duration::from_millis(100);
    loop {
        let path = "/api/issuesGetter/count?fields=count";
        let answer: Count = c.json("POST", path, Some(&body))?;
        let n = answer.count.unwrap_or(0);
        if n >= 0 {
            return Ok(n);
        }
        if Instant::now() + wait > until {
            return Err(Fault::Other(
                "YouTrack is still counting the issues; try again in a moment".into(),
            ));
        }
        sleep(wait);
        wait = (wait + wait / 2).min(Duration::from_secs(2));
    }
}

/// Each --category name and YouTrack's ID for it, in the order help lists them.
const CATEGORIES: [(&str, &str); 13] = [
    ("created", "IssueCreatedCategory"),
    ("resolved", "IssueResolvedCategory"),
    ("summary", "SummaryCategory"),
    ("description", "DescriptionCategory"),
    ("fields", "CustomFieldCategory"),
    ("comments", "CommentsCategory"),
    ("attachments", "AttachmentsCategory"),
    ("links", "LinksCategory"),
    ("tags", "TagsCategory"),
    ("work", "WorkItemCategory"),
    ("project", "ProjectCategory"),
    ("visibility", "IssueVisibilityCategory"),
    ("votes", "VotersCategory"),
];

/// The IDs for --category values, each a name or an ID; without any, all of CATEGORIES.
fn category_ids(values: &[String]) -> Result<Vec<&str>> {
    let mut ids: Vec<&str> = vec![];
    for v in values {
        let v = v.trim();
        let known = CATEGORIES
            .iter()
            .find(|(name, id)| name.eq_ignore_ascii_case(v) || id.eq_ignore_ascii_case(v));
        let id = match known {
            Some((_, id)) => id,
            None if v.ends_with("Category") => v,
            None => {
                return usage(format!(
                    "unknown --category {}: use one of {}, or a YouTrack category ID such as CustomFieldCategory",
                    quoted(v),
                    CATEGORIES.map(|(name, _)| name).join(", ")
                ));
            }
        };
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        ids = CATEGORIES.map(|(_, id)| id).into();
    }
    Ok(ids)
}

#[derive(Deserialize)]
struct Activity {
    id: Option<String>,
    timestamp: Option<i64>,
    author: Option<User>,
    category: Option<Category>,
    field: Option<FilterField>,
    added: Option<Json>,
    removed: Option<Json>,
}

#[derive(Deserialize)]
struct Category {
    id: Option<String>,
}

/// What an activity changed. YouTrack translates its name.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilterField {
    #[serde(rename = "$type")]
    wire: Option<String>,
    id: Option<String>,
    name: Option<String>,
    custom_field: Option<Named>,
}

impl FilterField {
    fn is_link(&self) -> bool {
        self.wire.as_deref() == Some("LinkTypeFilterField")
    }

    /// The field's name on an English instance; `phrases` are those of the link types, by field ID.
    fn canonical<'a>(&'a self, phrases: &'a [(String, String)]) -> &'a str {
        let id = self.id.as_deref();
        let own = match self.wire.as_deref() {
            Some("CustomFilterField") => self.custom_field.as_ref().and_then(|f| f.name.as_deref()),
            Some("PredefinedFilterField") => id,
            // Even its id is translated.
            Some("WorkItemFilterField") => Some("work"),
            Some("LinkTypeFilterField") => phrases
                .iter()
                .find(|(end, _)| Some(end.as_str()) == id)
                .map(|(_, phrase)| phrase.as_str()),
            _ => None,
        };
        own.filter(|n| !n.is_empty())
            .or(self.name.as_deref())
            .unwrap_or_default()
    }
}

impl Activity {
    /// The --category name, or YouTrack's ID when it has none.
    fn category(&self) -> &str {
        let id = self.category.as_ref().and_then(|c| c.id.as_deref());
        let id = id.unwrap_or_default();
        let known = CATEGORIES.iter().find(|(_, own)| *own == id);
        known.map_or(id, |(name, _)| name)
    }

    fn field<'a>(&'a self, phrases: &'a [(String, String)]) -> &'a str {
        self.field.as_ref().map_or("", |f| f.canonical(phrases))
    }
}

/// Adds an activity's value as text: a scalar as it is, an entity by the first attribute that names
/// it, a list item by item.
fn value_texts(v: &Json, out: &mut Vec<String>) {
    match v {
        Json::Null => {}
        Json::Array(items) => items.iter().for_each(|v| value_texts(v, out)),
        Json::Object(o) => {
            let text = |key: &&str| o.get(*key).and_then(Json::as_str);
            let minutes = o.get("minutes").and_then(Json::as_i64);
            match (text(&"$type"), minutes) {
                // The tag behind a star.
                (Some("StarWatchFolder"), _) => return out.push("Star".into()),
                (Some("PeriodValue" | "DurationValue"), Some(minutes)) => {
                    let [id, shown] = ["id", "presentation"].map(|k| text(&k).unwrap_or_default());
                    let shown = plain_period(id, shown, minutes);
                    if !shown.is_empty() {
                        return out.push(shown);
                    }
                }
                _ => {}
            }
            let name = ["name", "login", "idReadable", "presentation", "text"]
                .iter()
                .filter_map(text)
                .find(|s| !s.is_empty())
                .or_else(|| text(&"$type"));
            out.extend(name.map(String::from));
        }
        Json::String(s) => out.push(s.clone()),
        Json::Number(n) => out.push((n.as_f64().unwrap_or(0.0) as i64).to_string()),
        Json::Bool(b) => out.push(b.to_string()),
    }
}

fn texts(v: Option<&Json>) -> Vec<String> {
    let mut out = vec![];
    if let Some(v) = v {
        value_texts(v, &mut out);
    }
    out
}

fn activities(app: &App, p: &Parsed) -> Result<()> {
    p.exact_args(1, ONE_ISSUE)?;
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let Ok(limit) = usize::try_from(p.int("limit")) else {
        return usage(format!(
            "invalid --limit {}: use a positive number, or 0 for all",
            p.int("limit")
        ));
    };
    let ids = category_ids(p.list("category"))?.join(",");
    const VALUE: &str = "name,login,idReadable,presentation,text,id,minutes";
    let path = format!(
        "{}/activities?fields=id,timestamp,author(login,fullName),category(id),field(id,name,customField(name)),added({VALUE}),removed({VALUE})&categories={}",
        issue_path(&issue.id),
        escape(&ids).replace("%20", "+")
    );
    let (list, phrases) = on_issue(app, &issue, false, |c, host| {
        let list: Vec<Activity> =
            pages(c, &path, 0, limit).map_err(|f| not_found(f, c, host, &issue.id))?;
        let linked = |a: &Activity| a.field.as_ref().is_some_and(FilterField::is_link);
        let phrases = if list.iter().any(linked) {
            activity_phrases(c)?
        } else {
            vec![]
        };
        Ok((list, phrases))
    })?;
    if let Some(names) = json {
        let mut out = vec![];
        let strings = |out: &mut Vec<u8>, v: Option<&Json>| {
            json_list(out, texts(v), |out, s| json_str(out, &s));
        };
        json_list(&mut out, &list, |out, a| {
            json_object(out, &names, |out, name| match name {
                "id" => json_str(out, a.id.as_deref().unwrap_or_default()),
                "timestamp" => json_time(out, a.timestamp),
                "author" => json_user(out, a.author.as_ref()),
                "category" => json_str(out, a.category()),
                "field" => json_str(out, a.field(&phrases)),
                "added" => strings(out, a.added.as_ref()),
                _ => strings(out, a.removed.as_ref()),
            });
        });
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    if list.is_empty() {
        eprintln!("no matching changes on {}", issue.id);
        return Ok(());
    }
    let headers = ["time", "author", "category", "field", "removed", "added"];
    let mut t = Table::new(&app.io, &headers);
    for a in &list {
        // To the minute: 2026-10-06 07:00.
        let time = a.timestamp.map(|ms| rfc3339(ms)[..16].replace('T', " "));
        t.cell(&time.unwrap_or_default(), Style::Dim);
        t.cell(written(a.author.as_ref()), Style::Plain);
        t.cell(a.category(), Style::Dim);
        t.cell(a.field(&phrases), Style::Bold);
        t.cell(&texts(a.removed.as_ref()).join(", "), Style::Plain);
        t.cell(&texts(a.added.as_ref()).join(", "), Style::Accent);
    }
    print(&t.render())
}

fn watchers(app: &App, p: &Parsed) -> Result<()> {
    #[derive(Deserialize)]
    struct Answer {
        watchers: Option<Watchers>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Watchers {
        issue_watchers: Option<Vec<Watcher>>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Watcher {
        user: Option<User>,
        is_starred: Option<bool>,
    }

    p.exact_args(1, ONE_ISSUE)?;
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let path = format!(
        "{}?fields=idReadable,watchers(hasStar,issueWatchers(user(login,fullName),isStarred))",
        issue_path(&issue.id)
    );
    let answer: Answer = on_issue(app, &issue, false, |c, host| {
        c.json("GET", &path, None)
            .map_err(|f| not_found(f, c, host, &issue.id))
    })?;
    let list: Vec<(User, bool)> = answer
        .watchers
        .and_then(|w| w.issue_watchers)
        .into_iter()
        .flatten()
        .filter_map(|w| Some((w.user?, w.is_starred == Some(true))))
        .collect();
    if let Some(names) = json {
        let mut out = vec![];
        json_list(&mut out, &list, |out, (user, starred)| {
            json_object(out, &names, |out, name| match name {
                "login" => json_str(out, written(Some(user))),
                "fullName" => json_str(out, user.full_name.as_deref().unwrap_or_default()),
                _ => out.extend(starred.to_string().as_bytes()),
            });
        });
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    if list.is_empty() {
        eprintln!("nobody watches {}", issue.id);
        return Ok(());
    }
    let mut t = Table::new(&app.io, &["login", "name", "starred"]);
    for (user, starred) in &list {
        t.cell(written(Some(user)), Style::Bold);
        t.cell(user.full_name.as_deref().unwrap_or_default(), Style::Plain);
        t.cell(if *starred { "yes" } else { "" }, Style::Dim);
    }
    print(&t.render())
}
