//! `ytrack tag` and `ytrack query`, and the pager for the lists that are read whole.

use std::time::Instant;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::config::App;
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::{Client, go_duration};
use crate::issue::model::{User, json_list};
use crate::jq;
use crate::output::{Style, Table, json_fields, json_str, print, write_json};

/// Runs the command at `path`.
pub fn run(app: &App, path: &str, p: &Parsed) -> Result<()> {
    match path {
        "tag create" => tag_create(app, p),
        "tag list" => list(
            app,
            p,
            "/api/tags?fields=id,name,owner(login)",
            &["id", "name", "owner"],
            "no tags; `ytrack tag create <name>` creates one",
        ),
        _ => list(
            app,
            p,
            "/api/savedQueries?fields=id,name,query,owner(login)",
            &["id", "name", "owner", "query"],
            "no saved searches",
        ),
    }
}

/// Every item of the collection at `path`, which has a query already. A server may cap $top, so a
/// short first page does not end the walk.
pub fn all<T: DeserializeOwned>(c: &Client, path: &str) -> Result<Vec<T>> {
    let mut items: Vec<T> = vec![];
    let mut full = 0;
    let started = Instant::now();
    loop {
        let limit = c.timeout * 10;
        if started.elapsed() > limit {
            let after = go_duration(limit);
            return Err(Fault::Other(format!(
                "paginated request stopped after {after} (10 times the request timeout)"
            )));
        }
        let path = format!("{path}&$skip={}&$top=100", items.len());
        let page = c.json::<Option<Vec<T>>>("GET", &path, None)?;
        let page = page.unwrap_or_default();
        let n = page.len();
        items.extend(page);
        if n == 0 || n < full {
            return Ok(items);
        }
        if full == 0 {
            full = n.min(100);
        }
    }
}

/// Puts `head` before a failure's message, which keeps its kind and exit code.
pub fn within(head: &str, f: Fault) -> Fault {
    let msg = format!("{head}: {}", f.message());
    match f {
        Fault::Api { status, code, .. } => Fault::Api { status, code, msg },
        Fault::Auth(_) => Fault::Auth(msg),
        _ => Fault::Other(msg),
    }
}

pub fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// A tag or a saved search.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Entry {
    id: Option<String>,
    name: Option<String>,
    query: Option<String>,
    owner: Option<User>,
}

impl Entry {
    fn text(&self, column: &str) -> &str {
        let text = match column {
            "id" => &self.id,
            "name" => &self.name,
            "query" => &self.query,
            _ => self.owner.as_ref().map_or(&None, |o| &o.login),
        };
        text.as_deref().unwrap_or_default()
    }

    fn export(&self, names: &[String], out: &mut Vec<u8>) {
        json_object(out, names, |out, name| match self.text(name) {
            "" if name == "owner" => out.extend(b"null"),
            text => json_str(out, text),
        });
    }
}

/// Writes an object with these keys, whose values `each` writes.
pub fn json_object<S: AsRef<str>>(
    out: &mut Vec<u8>,
    names: &[S],
    mut each: impl FnMut(&mut Vec<u8>, &str),
) {
    out.push(b'{');
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        json_str(out, name.as_ref());
        out.push(b':');
        each(out, name.as_ref());
    }
    out.push(b'}');
}

fn list(app: &App, p: &Parsed, path: &str, columns: &[&str], none: &str) -> Result<()> {
    p.no_args()?;
    let json = json_fields(p)?;
    let (c, _) = app.client()?;
    let entries: Vec<Entry> = all(&c, path)?;
    if let Some(names) = json {
        let mut out = vec![];
        json_list(&mut out, &entries, |out, e| e.export(&names, out));
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    if entries.is_empty() {
        eprintln!("{none}");
        return Ok(());
    }
    let mut t = Table::new(&app.io, columns);
    for e in &entries {
        for column in columns {
            let style = match *column {
                "id" => Style::Dim,
                "name" => Style::Bold,
                "query" => Style::Accent,
                _ => Style::Plain,
            };
            t.cell(e.text(column), style);
        }
    }
    print(&t.render())
}

fn tag_create(app: &App, p: &Parsed) -> Result<()> {
    p.exact_args(1, "expected one tag name, e.g. regression")?;
    let json = json_fields(p)?;
    let name = p.args[0].trim();
    if name.is_empty() {
        return usage("the tag name is empty");
    }
    let (c, _) = app.client()?;
    let fields = "/api/tags?fields=id,name,owner(login)";
    let tags: Vec<Entry> = all(&c, fields)?;
    if let Some(t) = tags.iter().find(|t| same_name(t.text("name"), name)) {
        return Err(Fault::Other(format!(
            "tag {} already exists (ID {}); --tag and --add-tag take it as is",
            quoted(t.text("name")),
            t.text("id")
        )));
    }
    let mut body = String::from("{\"name\":");
    jq::quote(&mut body, name, jq::Escape::Html);
    body.push('}');
    let made = c.json::<Option<Entry>>("POST", fields, Some(&body));
    let made = made.map_err(|f| within(&format!("creating tag {}", quoted(name)), f))?;
    let tag = made.unwrap_or_default();
    if let Some(names) = json {
        let mut out = vec![];
        tag.export(&names, &mut out);
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    print(format!("{}\n", tag.text("name")).as_bytes())
}
