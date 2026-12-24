//! Issues and their custom fields: projection, decoding, JSON export and `issue list`.

use std::time::Instant;

use serde::Deserialize;
use serde_json::value::RawValue;

use crate::config::{App, Host};
use crate::fault::{quoted, usage, Fault, Result};
use crate::flags::Parsed;
use crate::http::{escape, go_duration, now_ms, Client};
use crate::output::{
    json_str, print, priority_style, rfc3339, state_style, time_ago, Io, Style, Table,
};

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct User {
    login: Option<String>,
    full_name: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Named {
    name: Option<String>,
    short_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireField<'a> {
    #[serde(rename = "$type", default)]
    wire: String,
    #[serde(default)]
    name: String,
    #[serde(borrow, default)]
    value: Option<&'a RawValue>,
    #[serde(default)]
    project_custom_field: Option<ProjectField>,
}

#[derive(Deserialize)]
struct ProjectField {
    field: Option<FieldInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FieldInfo {
    field_type: Option<FieldType>,
}

#[derive(Deserialize)]
struct FieldType {
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", bound(deserialize = "'de: 'a"))]
struct Issue<'a> {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    id_readable: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    project: Option<Named>,
    #[serde(default)]
    reporter: Option<User>,
    created: Option<i64>,
    updated: Option<i64>,
    resolved: Option<i64>,
    #[serde(default)]
    tags: Option<Vec<Named>>,
    #[serde(borrow, default)]
    custom_fields: Option<Vec<WireField<'a>>>,
}

/// One custom field value.
enum Value {
    Named(String),
    Person(User),
    Period(i64, String),
    Date(i64),
    Moment(i64),
    Scalar(String),
    Raw(String),
}

/// A decoded custom field. Decoding never fails: an unknown $type or a value of another shape
/// degrades to kind "unknown" with the raw JSON kept.
struct Field {
    kind: &'static str,
    multi: bool,
    values: Vec<Value>,
}

fn kind_of(wire: &str) -> &'static str {
    match wire {
        "SingleEnumIssueCustomField" | "MultiEnumIssueCustomField" => "enum",
        "StateIssueCustomField" | "StateMachineIssueCustomField" => "state",
        "SingleUserIssueCustomField" | "MultiUserIssueCustomField" => "user",
        "SingleGroupIssueCustomField" | "MultiGroupIssueCustomField" => "group",
        "SingleVersionIssueCustomField" | "MultiVersionIssueCustomField" => "version",
        "SingleBuildIssueCustomField" | "MultiBuildIssueCustomField" => "build",
        "SingleOwnedIssueCustomField" | "MultiOwnedIssueCustomField" => "owned",
        "PeriodIssueCustomField" => "period",
        "DateIssueCustomField" => "date",
        "TextIssueCustomField" => "text",
        "SimpleIssueCustomField" => "simple",
        _ => "unknown",
    }
}

#[derive(Deserialize)]
struct WirePeriod {
    minutes: i64,
    presentation: Option<String>,
}

#[derive(Deserialize)]
struct WireText {
    text: Option<String>,
}

fn decode_value(kind: &str, raw: &str) -> Option<Option<Value>> {
    Some(Some(match kind {
        "user" => serde_json::from_str::<User>(raw)
            .ok()
            .filter(|u| u.login.is_some())
            .map(Value::Person)?,
        "period" => serde_json::from_str::<WirePeriod>(raw)
            .ok()
            .map(|p| Value::Period(p.minutes, p.presentation.unwrap_or_default()))?,
        "date" => Value::Date(raw.parse().ok()?),
        "datetime" => Value::Moment(raw.parse().ok()?),
        "text" => {
            return serde_json::from_str::<WireText>(raw)
                .ok()
                .map(|t| t.text.map(Value::Named))
        }
        "simple"
            if raw.starts_with(['"', '-']) || raw.starts_with(|c: char| c.is_ascii_digit()) =>
        {
            Value::Scalar(raw.into())
        }
        "simple" => return None,
        _ => Value::Named(serde_json::from_str::<Named>(raw).ok()?.name?),
    }))
}

impl WireField<'_> {
    fn is_date_time(&self) -> bool {
        let info = self
            .project_custom_field
            .as_ref()
            .and_then(|p| p.field.as_ref())
            .and_then(|f| f.field_type.as_ref());
        info.and_then(|t| t.id.as_deref()) == Some("date and time")
    }

    fn decode(&self) -> Field {
        let mut kind = kind_of(&self.wire);
        if kind == "simple" && self.is_date_time() {
            kind = "datetime";
        }
        let multi = self.wire.starts_with("Multi") && kind != "unknown";
        let Some(raw) = self.value.map(RawValue::get) else {
            return Field {
                kind,
                multi,
                values: vec![],
            };
        };
        let values = if kind == "unknown" {
            None
        } else if multi {
            serde_json::from_str::<Vec<&RawValue>>(raw)
                .ok()
                .and_then(|v| v.iter().map(|x| decode_value(kind, x.get())?).collect())
        } else {
            decode_value(kind, raw).map(|v| v.into_iter().collect())
        };
        values.map_or_else(
            || Field {
                kind: "unknown",
                multi: false,
                values: vec![Value::Raw(raw.into())],
            },
            |values| Field {
                kind,
                multi,
                values,
            },
        )
    }

    fn text(&self) -> String {
        self.decode()
            .values
            .iter()
            .map(Value::text)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl User {
    fn export(&self, out: &mut Vec<u8>) {
        out.extend(b"{\"fullName\":");
        json_str(out, self.full_name.as_deref().unwrap_or_default());
        out.extend(b",\"login\":");
        json_str(out, self.login.as_deref().unwrap_or_default());
        out.push(b'}');
    }
}

impl Value {
    fn text(&self) -> String {
        match self {
            Value::Named(s) | Value::Raw(s) => s.clone(),
            Value::Person(u) => u
                .full_name
                .clone()
                .filter(|n| !n.is_empty())
                .or_else(|| u.login.clone())
                .unwrap_or_default(),
            Value::Period(m, p) => {
                if p.is_empty() {
                    format!("{m}m")
                } else {
                    p.clone()
                }
            }
            Value::Date(ms) => rfc3339(*ms)[..10].into(),
            Value::Moment(ms) => rfc3339(*ms),
            Value::Scalar(raw) => serde_json::from_str(raw).unwrap_or_else(|_| raw.clone()),
        }
    }

    fn export(&self, out: &mut Vec<u8>) {
        match self {
            Value::Person(u) => u.export(out),
            Value::Period(m, p) => {
                out.extend(format!("{{\"minutes\":{m},\"presentation\":").as_bytes());
                json_str(out, p);
                out.push(b'}');
            }
            Value::Scalar(raw) => out.extend(raw.as_bytes()),
            // Go compacts raw JSON as it writes it.
            Value::Raw(raw) => match serde_json::from_str::<serde_json::Value>(raw) {
                Ok(v) if raw.contains([' ', '\n', '\t']) => out.extend(v.to_string().as_bytes()),
                _ => out.extend(raw.as_bytes()),
            },
            _ => json_str(out, &self.text()),
        }
    }
}

/// Writes `items` as a JSON array.
fn json_list<T>(
    out: &mut Vec<u8>,
    items: impl IntoIterator<Item = T>,
    mut each: impl FnMut(&mut Vec<u8>, T),
) {
    out.push(b'[');
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        each(out, item);
    }
    out.push(b']');
}

impl Issue<'_> {
    fn field(&self, name: &str) -> Option<&WireField<'_>> {
        self.custom_fields.as_ref()?.iter().find(|f| f.name == name)
    }

    fn field_text(&self, name: &str) -> String {
        self.field(name).map(WireField::text).unwrap_or_default()
    }

    fn assignee(&self) -> Option<User> {
        let f = self.field("Assignee")?.decode();
        match f.values.into_iter().next() {
            Some(Value::Person(u)) if !f.multi => Some(u),
            _ => None,
        }
    }

    /// Writes the attribute `name` as JSON.
    fn export(&self, name: &str, host: &Host, out: &mut Vec<u8>) {
        let text =
            |out: &mut Vec<u8>, s: &Option<String>| json_str(out, s.as_deref().unwrap_or_default());
        let user = |out: &mut Vec<u8>, u: Option<&User>| match u {
            Some(u) => u.export(out),
            None => out.extend(b"null"),
        };
        let time = |out: &mut Vec<u8>, t: Option<i64>| match t {
            Some(ms) => json_str(out, &rfc3339(ms)),
            None => out.extend(b"null"),
        };
        match name {
            "id" => text(out, &self.id),
            "idReadable" => text(out, &self.id_readable),
            "summary" => text(out, &self.summary),
            "description" => text(out, &self.description),
            "project" => match &self.project {
                Some(p) => {
                    out.extend(b"{\"name\":");
                    text(out, &p.name);
                    out.extend(b",\"shortName\":");
                    text(out, &p.short_name);
                    out.push(b'}');
                }
                None => out.extend(b"null"),
            },
            "state" => json_str(out, &self.field_text("State")),
            "priority" => json_str(out, &self.field_text("Priority")),
            "assignee" => user(out, self.assignee().as_ref()),
            "reporter" => user(out, self.reporter.as_ref()),
            "created" => time(out, self.created),
            "updated" => time(out, self.updated),
            "resolved" => time(out, self.resolved),
            "tags" => json_list(out, self.tags.iter().flatten(), |out, t| text(out, &t.name)),
            "url" => json_str(
                out,
                &format!(
                    "{}/issue/{}",
                    host.url,
                    self.id_readable.as_deref().unwrap_or_default()
                ),
            ),
            "customFields" => json_list(out, self.custom_fields.iter().flatten(), |out, wire| {
                let f = wire.decode();
                out.extend(format!("{{\"kind\":\"{}\",\"name\":", f.kind).as_bytes());
                json_str(out, &wire.name);
                out.extend(b",\"value\":");
                match (f.multi, f.values.first()) {
                    (true, _) => json_list(out, &f.values, |out, v| v.export(out)),
                    (false, Some(v)) => v.export(out),
                    (false, None) => out.extend(b"null"),
                }
                out.push(b'}');
            }),
            _ => out.extend(b"null"),
        }
    }
}

const ATTRS: &[(&str, &str)] = &[
    ("id", "id"),
    ("idReadable", "idReadable"),
    ("summary", "summary"),
    ("description", "description"),
    ("project", "project(shortName,name)"),
    ("reporter", "reporter(login,fullName)"),
    ("created", "created"),
    ("updated", "updated"),
    ("resolved", "resolved"),
    ("tags", "tags(name)"),
    ("url", "idReadable"),
];

/// The fields= projection for attribute names, in a fixed order, plus the customFields= filters.
fn projection(attrs: &[String]) -> (String, String) {
    let has = |name: &str| attrs.iter().any(|a| a == name);
    let mut parts: Vec<&str> = vec![];
    for (name, wire) in ATTRS {
        if has(name) && !parts.contains(wire) {
            parts.push(wire);
        }
    }
    let mut filters = String::new();
    if has("customFields") {
        parts.push("customFields(name,projectCustomField(field(fieldType(id))),value(name,login,fullName,minutes,presentation,text))");
    } else {
        for (name, field) in [
            ("state", "State"),
            ("priority", "Priority"),
            ("assignee", "Assignee"),
        ] {
            if has(name) {
                filters += &format!("&customFields={field}");
            }
        }
        if !filters.is_empty() {
            parts.push("customFields(name,value(name,login,fullName))");
        }
    }
    (parts.join(","), filters)
}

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
        return usage(format!("{flag} {} contains a brace, which a query term cannot hold; write the query with --query instead", quoted(v)));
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

/// Rewrites the English-only keyword "for:" to "Assignee:" outside braces and quotes.
fn normalize_search(q: &str) -> (String, bool) {
    let b = q.as_bytes();
    let blank = |c: u8| c == b' ' || (9..=13).contains(&c);
    let (mut out, mut from, mut depth, mut in_quotes, mut i) = (String::new(), 0, 0, false, 0);
    while i < b.len() {
        match b[i] {
            c if in_quotes => in_quotes = c != b'"',
            b'"' if depth == 0 => in_quotes = true,
            b'{' => depth += 1,
            b'}' if depth > 0 => depth -= 1,
            _ => {}
        }
        let at_word = !in_quotes && depth == 0 && (i == 0 || blank(b[i - 1]) || b[i - 1] == b'(');
        if at_word
            && b.len() >= i + 4
            && b[i..i + 4].eq_ignore_ascii_case(b"for:")
            && !q[i + 4..].trim().is_empty()
        {
            out += &q[from..i];
            out += "Assignee:";
            i += 4;
            from = i;
            continue;
        }
        i += 1;
    }
    out += &q[from..];
    (out, from > 0)
}

fn shell_arg(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:@%+=,".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.into()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The sorted, distinct --json fields; None without --json, --jq or --template.
fn json_fields(p: &Parsed) -> Result<Option<Vec<String>>> {
    if p.changed("jq") && p.changed("template") {
        return usage("cannot use `--jq` and `--template` together");
    }
    let known: Vec<String> = p
        .spec
        .notes
        .get("help:json-fields")
        .map(|s| s.split(',').map(String::from).collect())
        .unwrap_or_default();
    if !p.changed("json") {
        return Ok((p.changed("jq") || p.changed("template")).then_some(known));
    }
    let mut names = p.list("json").to_vec();
    if let Some(bad) = names.iter().find(|n| !known.contains(n)) {
        return usage(format!(
            "unknown JSON field: {}\nAvailable fields:\n  {}",
            quoted(bad),
            known.join("\n  ")
        ));
    }
    if names.is_empty() {
        return usage("flag needs an argument: --json");
    }
    names.sort();
    names.dedup();
    Ok(Some(names))
}

fn write_json(io: &Io, p: &Parsed, doc: &[u8]) -> Result<()> {
    if p.changed("jq") || p.changed("template") || io.color {
        return Err(Fault::Other(
            "--jq, --template and colored JSON are not ported yet".into(),
        ));
    }
    print(doc)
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
    let (sent, changed) = normalize_search(q);
    if changed {
        eprintln!("note: searching \"Assignee:\" for \"for:\", which YouTrack understands in every language");
    }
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
                format!("\n`ytrack issue list -q {} --query-assist` shows YouTrack's completions for the query", shell_arg(&query))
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

#[cfg(test)]
mod tests {
    use super::normalize_search;

    #[test]
    fn given_for_as_a_keyword_it_is_rewritten_outside_braces_and_quotes() {
        assert_eq!(normalize_search("for: me").0, "Assignee: me");
        assert_eq!(
            normalize_search("(for: me or for: jroe)").0,
            "(Assignee: me or Assignee: jroe)"
        );
        assert_eq!(
            normalize_search("for:{John Doe} summary: {x for: y}").0,
            "Assignee:{John Doe} summary: {x for: y}"
        );
        for same in ["\"for: me\" project: APP", "xfor: me", "-for: me"] {
            assert!(!normalize_search(same).1, "{same}");
        }
    }
}
