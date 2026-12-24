//! `ytrack work-item report`: the time one person spent, per issue and per day.

use std::collections::BTreeMap;

use super::{ATTRS, FIELDS, Range, WorkItem, current_login, day_of};
use crate::config::{App, Host};
use crate::fault::{Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::escape;
use crate::issue::issue_url;
use crate::issue::model::json_list;
use crate::lookup::{all, json_object};
use crate::output::{Style, Table, json_fields, json_str, print, write_json};
use crate::worktime::format_minutes;

/// Minutes by issue or by day.
type Totals = Vec<(String, i64)>;

fn totals(items: &[WorkItem], key: impl Fn(&WorkItem) -> String) -> Totals {
    let mut sums = BTreeMap::new();
    for i in items {
        *sums.entry(key(i)).or_insert(0) += i.minutes();
    }
    sums.into_iter().collect()
}

/// Most time first, then by ID.
fn by_issue(items: &[WorkItem]) -> Totals {
    let mut all = totals(items, |i| i.owner().into());
    all.sort_by_key(|(_, minutes)| std::cmp::Reverse(*minutes));
    all
}

fn by_day(items: &[WorkItem]) -> Totals {
    totals(items, WorkItem::day)
}

fn table(app: &App, column: &str, rows: &Totals) -> Vec<u8> {
    let mut t = Table::new(&app.io, &[column, "time"]);
    for (key, minutes) in rows {
        t.cell(key, Style::Accent);
        t.cell(&format_minutes(*minutes), Style::Bold);
    }
    t.render()
}

pub fn run(app: &App, p: &Parsed) -> Result<()> {
    p.no_args()?;
    let json = json_fields(p)?;
    let range = Range::new(p)?;
    let mut author = p.text("author").trim().to_string();
    if author.is_empty() {
        return usage("--author needs a login, or me");
    }
    let project = p.text("project").trim();
    if project.contains(['{', '}']) {
        return usage(format!(
            "--project {} contains a brace, which a query term cannot hold",
            quoted(project)
        ));
    }
    let (c, host) = app.client()?;
    if author.eq_ignore_ascii_case("me") {
        author = current_login(&c, &host)?;
    }
    let (since, until) = (range.since.map(day_of), range.until.map(day_of));
    let query = (!project.is_empty()).then(|| format!("project: {{{project}}}"));
    let mut path = format!("/api/workItems?fields={FIELDS}");
    // Sorted by name, as Go encodes them.
    for (name, value) in [
        ("author", Some(&author).filter(|a| !a.is_empty())),
        ("endDate", until.as_ref()),
        ("query", query.as_ref()),
        ("startDate", since.as_ref()),
    ] {
        if let Some(value) = value {
            path += &format!("&{name}={}", escape(value).replace("%20", "+"));
        }
    }
    let items: Vec<WorkItem> = all(&c, &path)?;
    let minutes: i64 = items.iter().map(WorkItem::minutes).sum();
    if let Some(names) = json {
        let text = |out: &mut Vec<u8>, text: Option<&str>| match text {
            Some(t) => json_str(out, t),
            None => out.extend(b"null"),
        };
        let mut out = vec![];
        json_object(&mut out, &names, |out, name| match name {
            "author" => json_str(out, &author),
            "since" => text(out, since.as_deref()),
            "until" => text(out, until.as_deref()),
            "project" => text(out, Some(project).filter(|p| !p.is_empty())),
            "minutes" => out.extend(minutes.to_string().as_bytes()),
            "duration" => json_str(out, &format_minutes(minutes)),
            "issues" => rows(out, &by_issue(&items), "issue", Some(&host)),
            "days" => rows(out, &by_day(&items), "date", None),
            _ => json_list(out, &items, |out, i| i.export(&ATTRS, &host, "", out)),
        });
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    if items.is_empty() {
        eprintln!("no work items by {author} match");
        return Ok(());
    }
    let issues = by_issue(&items);
    let mut out = table(app, "issue", &issues);
    out.push(b'\n');
    out.extend(table(app, "date", &by_day(&items)));
    out.extend(format!("\ntotal\t{}\n", format_minutes(minutes)).as_bytes());
    print(&out)?;
    if app.io.out_tty {
        eprintln!(
            "{} work items by {author} on {} issues",
            items.len(),
            issues.len()
        );
    }
    Ok(())
}

/// Writes totals as JSON, whose key is called `key`; issues get the URL on their host.
fn rows(out: &mut Vec<u8>, rows: &Totals, key: &str, host: Option<&Host>) {
    let names: &[&str] = match host {
        Some(_) => &["duration", "issue", "minutes", "url"],
        None => &["date", "duration", "minutes"],
    };
    json_list(out, rows, |out, (id, minutes)| {
        json_object(out, names, |out, name| match (name, host) {
            ("duration", _) => json_str(out, &format_minutes(*minutes)),
            ("minutes", _) => out.extend(minutes.to_string().as_bytes()),
            ("url", Some(host)) => json_str(out, &issue_url(host, id)),
            _ => {
                debug_assert_eq!(name, key);
                json_str(out, id);
            }
        });
    });
}
