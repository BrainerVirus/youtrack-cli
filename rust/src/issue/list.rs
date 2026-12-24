//! `ytrack issue list`.

use serde::Deserialize;

use super::keywords::search_query;
use super::model::{Issue, User, json_list, json_number, json_object, projection};
use super::shell_arg;
use crate::config::App;
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::{Client, decode, escape, now_ms};
use crate::jq::{Escape, quote};
use crate::output::{
    Style, Table, json_fields, json_str, print, priority_style, rfc3339, state_style, time_ago,
    write_json,
};

/// Pages through issues and gives each page to `each`.
fn walk_issues(
    c: &Client,
    query: &str,
    attrs: &[String],
    limit: usize,
    mut each: impl FnMut(&[Issue]),
) -> Result<usize> {
    let (fields, filters) = projection(attrs);
    let query = if query.is_empty() {
        String::new()
    } else {
        format!("&query={}", escape(query))
    };
    let mut total = 0;
    let path = format!("/api/issues?fields={fields}{query}{filters}");
    c.pages(&path, 0, limit, |path, body, wanted| {
        let mut mended = vec![];
        let page: Option<Vec<Issue>> = decode(path, body, &mut mended)?;
        let page = page.unwrap_or_default();
        let kept = page.len().min(wanted);
        each(&page[..kept]);
        total += kept;
        Ok(page.len())
    })?;
    Ok(total)
}

/// Quotes a query value with braces when it is more than one word.
fn term(flag: &str, value: &str) -> Result<String> {
    let v = value.trim();
    if v.contains(['{', '}']) {
        return usage(format!(
            "{flag} {} contains a brace, which a query term cannot hold; write the query with --query instead",
            quoted(v)
        ));
    }
    Ok(if v.contains([' ', '\t', ',', ':', '#', '(', ')']) {
        format!("{{{v}}}")
    } else {
        v.into()
    })
}

fn sort_term(s: &str) -> Result<String> {
    let mut words: Vec<&str> = s.split_whitespace().collect();
    let Some(last) = words.last().map(|w| w.to_ascii_lowercase()) else {
        return usage("--sort needs an attribute, e.g. --sort 'updated desc'");
    };
    let mut order = String::new();
    if last == "asc" || last == "desc" {
        words.pop();
        if words.is_empty() {
            return usage(format!(
                "--sort needs an attribute before {}",
                quoted(&last)
            ));
        }
        order = format!(" {last}");
    }
    Ok(format!(
        "sort by: {}{order}",
        term("--sort", &words.join(" "))?
    ))
}

fn build_query(p: &Parsed, query: &str, assignee: &str) -> Result<String> {
    let mut parts: Vec<String> = vec![];
    if !query.trim().is_empty() {
        parts.push(query.trim().into());
    } else if p.text("state").is_empty() && !p.on("all") {
        parts.push("#Unresolved".into());
    }
    for (flag, field, value) in [
        ("--project", "project", p.text("project")),
        ("--assignee", "Assignee", assignee),
        ("--state", "State", p.text("state")),
    ] {
        if !value.is_empty() {
            parts.push(format!("{field}: {}", term(flag, value)?));
        }
    }
    if !p.text("sort").is_empty() {
        parts.push(sort_term(p.text("sort"))?);
    }
    Ok(parts.join(" "))
}

/// Points at --query-assist when YouTrack could not read a query.
pub fn assist_hint(f: Fault, query: &str) -> Fault {
    match f {
        Fault::Api {
            status: 400,
            code,
            msg,
        } => Fault::Api {
            status: 400,
            code,
            msg: format!(
                "{msg}\n`ytrack issue list -q {} --query-assist` shows YouTrack's completions for the query",
                shell_arg(query)
            ),
        },
        f => f,
    }
}

pub fn issue_list(app: &App, p: &Parsed) -> Result<()> {
    let assist = p.on("query-assist");
    let json = if assist {
        assist_fields(p)?
    } else {
        json_fields(p)?
    };
    let q = p.text("query");
    if !assist
        && json.is_some()
        && (q.trim().starts_with('.') || q.contains('|') || q.contains("[]"))
    {
        return usage(format!(
            "-q is --query in `issue list` and {} looks like a jq expression; did you mean --jq?",
            quoted(q)
        ));
    }
    let Ok(limit) = usize::try_from(p.int("limit")) else {
        return usage(format!(
            "invalid --limit {}: use a positive number, or 0 for all",
            p.int("limit")
        ));
    };
    if assist {
        if q.is_empty() {
            return usage("`--query-assist` completes --query; pass the query to complete with -q");
        }
        return query_assist(app, p, q, json);
    }
    let mut assignee = p.text("assignee").to_string();
    build_query(p, q, &assignee)?;
    let (c, host) = app.client()?;
    if assignee.trim().eq_ignore_ascii_case("me") {
        let me: User = c.json("GET", "/api/users/me?fields=login,fullName", None)?;
        assignee = me.login.unwrap_or_default();
    }
    let sent = search_query(q);
    let query = build_query(p, &sent, &assignee)?;
    let hint = |f: Fault| match f {
        // YouTrack answers a search for a user it does not know as it does a malformed query.
        Fault::Api {
            status: 400,
            code,
            msg,
        } if code == "invalid_query" && !assignee.is_empty() => Fault::Api {
            status: 400,
            code,
            msg: format!(
                "{msg}; is {} a YouTrack login? (--assignee takes a login or me)",
                quoted(assignee.trim())
            ),
        },
        f => assist_hint(f, &query),
    };
    if let Some(names) = json {
        let mut out = vec![b'['];
        walk_issues(&c, &query, &names, limit, |page| {
            for issue in page {
                if out.len() > 1 {
                    out.push(b',');
                }
                json_object(&mut out, &names, |out, name| issue.export(name, &host, out));
            }
        })
        .map_err(hint)?;
        out.extend(b"]\n");
        return write_json(&app.io, p, &out);
    }
    let headers = ["id", "summary", "state", "priority", "assignee", "updated"];
    let attrs = [
        "idReadable",
        "summary",
        "state",
        "priority",
        "assignee",
        "updated",
    ]
    .map(String::from);
    let mut t = Table::new(&app.io, &headers);
    let now = now_ms();
    let n = walk_issues(&c, &query, &attrs, limit, |page| {
        for issue in page {
            let (state, priority) = (issue.field_text("State"), issue.field_text("Priority"));
            t.cell(
                issue.id_readable.as_deref().unwrap_or_default(),
                Style::Accent,
            );
            t.cell(issue.summary.as_deref().unwrap_or_default(), Style::Bold);
            t.cell(&state, state_style(&state, issue.resolved.is_some()));
            t.cell(&priority, priority_style(&priority));
            t.cell(
                &issue.assignee().and_then(|u| u.login).unwrap_or_default(),
                Style::Plain,
            );
            let updated = issue.updated.map(|ms| {
                if app.io.out_tty {
                    time_ago(now, ms)
                } else {
                    rfc3339(ms)
                }
            });
            t.cell(&updated.unwrap_or_default(), Style::Dim);
        }
    })
    .map_err(hint)?;
    if n == 0 {
        eprintln!("no issues match your search");
        return Ok(());
    }
    print(&t.render())
}

const ASSIST_FIELDS: [&str; 5] = [
    "query",
    "option",
    "description",
    "completionStart",
    "completionEnd",
];

/// --json with --query-assist, which has fields of its own.
fn assist_fields(p: &Parsed) -> Result<Option<Vec<String>>> {
    let (jq, template) = (p.text("jq"), p.text("template"));
    if !jq.is_empty() && !template.is_empty() {
        return usage("cannot use `--jq` and `--template` together");
    }
    let mut names = p.list("json").to_vec();
    if !p.changed("json") {
        if jq.is_empty() && template.is_empty() {
            return Ok(None);
        }
        names = ASSIST_FIELDS.map(String::from).into();
    }
    if let Some(bad) = names.iter().find(|n| !ASSIST_FIELDS.contains(&n.as_str())) {
        return usage(format!(
            "unknown JSON field for --query-assist: {}\nAvailable fields:\n  {}",
            quoted(bad),
            ASSIST_FIELDS.join("\n  ")
        ));
    }
    names.sort();
    names.dedup();
    Ok(Some(names))
}

#[derive(Deserialize)]
struct Suggestions {
    suggestions: Option<Vec<Suggestion>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Suggestion {
    option: Option<String>,
    description: Option<String>,
    prefix: Option<String>,
    suffix: Option<String>,
    /// The part of the query it replaces, in UTF-16 units.
    completion_start: Option<i64>,
    completion_end: Option<i64>,
}

impl Suggestion {
    fn apply(&self, query: &[u16]) -> String {
        let at = |n: Option<i64>| usize::try_from(n.unwrap_or(0)).map_or(0, |n| n.min(query.len()));
        let start = at(self.completion_start);
        let end = at(self.completion_end).max(start);
        let mut out = String::from_utf16_lossy(&query[..start]);
        for part in [&self.prefix, &self.option, &self.suffix] {
            out += part.as_deref().unwrap_or_default();
        }
        out + &String::from_utf16_lossy(&query[end..])
    }
}

/// Prints YouTrack's completions for the end of a query.
fn query_assist(app: &App, p: &Parsed, query: &str, json: Option<Vec<String>>) -> Result<()> {
    let (c, _) = app.client()?;
    let units: Vec<u16> = query.encode_utf16().collect();
    let mut body = format!("{{\"caret\":{},\"query\":", units.len());
    quote(&mut body, query, Escape::Html);
    body.push('}');
    let path = "/api/search/assist?fields=suggestions(option,description,prefix,suffix,completionStart,completionEnd)";
    let found: Option<Suggestions> = c.json("POST", path, Some(&body))?;
    let found = found.and_then(|f| f.suggestions).unwrap_or_default();
    if let Some(names) = json {
        let mut out = vec![];
        json_list(&mut out, &found, |out, s| {
            json_object(out, &names, |out, name| match name {
                "query" => json_str(out, &s.apply(&units)),
                "option" => json_str(out, s.option.as_deref().unwrap_or_default()),
                "description" => json_str(out, s.description.as_deref().unwrap_or_default()),
                "completionStart" => json_number(out, s.completion_start),
                _ => json_number(out, s.completion_end),
            });
        });
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    if found.is_empty() {
        eprintln!("YouTrack has no completions for {}", quoted(query));
        return Ok(());
    }
    let mut t = Table::new(&app.io, &["query", "description"]);
    for s in &found {
        t.cell(&s.apply(&units), Style::Bold);
        t.cell(s.description.as_deref().unwrap_or_default(), Style::Dim);
    }
    print(&t.render())
}
