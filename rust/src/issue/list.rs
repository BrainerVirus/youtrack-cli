//! `ytrack issue list`.

use std::time::Instant;

use super::keywords::search_query;
use super::model::{Issue, User, projection};
use super::shell_arg;
use crate::config::App;
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::{Client, escape, go_duration, now_ms};
use crate::output::{
    Style, Table, json_fields, print, priority_style, rfc3339, state_style, time_ago, write_json,
};

/// Pages through issues and gives each page to `each`. A server may cap $top, so a short first
/// page does not end the walk.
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
    let (mut total, mut cap, mut first) = (0, 100, true);
    let started = Instant::now();
    loop {
        if started.elapsed() > c.timeout * 10 {
            let after = go_duration(c.timeout * 10);
            return Err(Fault::Other(format!(
                "paginated request stopped after {after} (10 times the request timeout)"
            )));
        }
        let top = if limit > 0 {
            (limit - total).min(100)
        } else {
            100
        };
        let path = format!("/api/issues?fields={fields}{query}{filters}&$skip={total}&$top={top}");
        let body = c.call("GET", &path, None)?;
        let page: Vec<Issue> = serde_json::from_slice(&body)
            .map_err(|e| Fault::Other(format!("decoding /api/issues response: {e}")))?;
        let n = page.len();
        let keep = if limit > 0 { n.min(limit - total) } else { n };
        each(&page[..keep]);
        total += keep;
        if (limit > 0 && total >= limit) || n == 0 || (!first && n < top.min(cap)) {
            return Ok(total);
        }
        if first {
            cap = top.min(n);
        }
        first = false;
    }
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

pub fn issue_list(app: &App, p: &Parsed) -> Result<()> {
    let json = json_fields(p)?;
    let q = p.text("query");
    if json.is_some() && (q.trim().starts_with('.') || q.contains('|') || q.contains("[]")) {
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
        Fault::Api {
            status: 400,
            code,
            msg,
        } => {
            let more = if code == "invalid_query" && !assignee.is_empty() {
                format!(
                    "; is {} a YouTrack login? (--assignee takes a login or me)",
                    quoted(assignee.trim())
                )
            } else {
                format!(
                    "\n`ytrack issue list -q {} --query-assist` shows YouTrack's completions for the query",
                    shell_arg(&query)
                )
            };
            Fault::Api {
                status: 400,
                code,
                msg: msg + &more,
            }
        }
        f => f,
    };
    if let Some(names) = json {
        let mut out = vec![b'['];
        walk_issues(&c, &query, &names, limit, |page| {
            for issue in page {
                out.extend(if out.len() > 1 { ",{" } else { "{" }.as_bytes());
                for (k, name) in names.iter().enumerate() {
                    out.extend(format!("{}\"{name}\":", if k > 0 { "," } else { "" }).as_bytes());
                    issue.export(name, &host, &mut out);
                }
                out.push(b'}');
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
