//! `ytrack project fields`, and a project's custom fields for the commands that write them.

pub mod define;
pub mod encode;
pub mod resolve;
pub mod wire;

use serde::Deserialize;

use crate::config::{App, warn};
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::{Client, escape, escape_segment};
use crate::issue::model::json_list;
use crate::output::{Style, Table, json_fields, json_str, print, write_json};

use crate::fold::same_text;
use define::{DEFINITION, Definition, Kind, USERS, User};
use wire::{get, or_default, pages, wrap};

#[derive(Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct Project {
    #[serde(deserialize_with = "or_default")]
    pub id: String,
    #[serde(deserialize_with = "or_default")]
    pub short_name: String,
    #[serde(deserialize_with = "or_default")]
    pub name: String,
    #[serde(deserialize_with = "or_default")]
    pub archived: bool,
}

/// Finds a project that is not archived: by its exact short name, then ignoring case, then by its
/// name ignoring case, which only one project may have.
pub fn find_project(c: &Client, key: &str) -> Result<Project> {
    let path = "/api/admin/projects?fields=id,shortName,name,archived";
    let mut all: Vec<Project> = pages(c, path, "[]adapter.wire")?;
    all.retain(|p| !p.archived);
    let steps: [&dyn Fn(&Project) -> bool; 3] = [
        &|p| p.short_name == key,
        &|p| same_text(&p.short_name, key),
        &|p| same_text(&p.name, key),
    ];
    for step in steps {
        let found: Vec<&Project> = all.iter().filter(|p| step(p)).collect();
        match found[..] {
            [] => {}
            [one] => return Ok(one.clone()),
            _ => {
                let names: Vec<&str> = found.iter().map(|p| p.short_name.as_str()).collect();
                return usage(format!(
                    "project {} is ambiguous; use one of the short names:\n  {}",
                    quoted(key),
                    names.join("\n  ")
                ));
            }
        }
    }
    let names: Vec<&str> = all.iter().map(|p| p.short_name.as_str()).collect();
    usage(format!(
        "unknown project {}; projects you can use:\n  {}",
        quoted(key),
        names.join("\n  ")
    ))
}

/// The definitions in a project's settings, which only those who may read the settings see.
/// YouTrack answers others with an empty list or a 403, which gives none here.
pub fn from_settings(c: &Client, p: &Project, defaults: bool) -> Result<Vec<Definition>> {
    let more = if defaults {
        ",defaultValues(name,login)"
    } else {
        ""
    };
    let id = escape_segment(&p.id);
    let path = format!("/api/admin/projects/{id}/customFields?fields={DEFINITION}{more}");
    readable(pages(c, &path, "[]customfields.Definition"), p)
}

fn readable(got: Result<Vec<Definition>>, p: &Project) -> Result<Vec<Definition>> {
    match got {
        Err(Fault::Api { status: 403, .. }) => Ok(vec![]),
        got => got.map_err(|f| {
            wrap(f, |why| {
                format!(
                    "reading the custom fields of project {}: {why}",
                    p.short_name
                )
            })
        }),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ThroughIssue {
    project: Option<Project>,
    #[serde(deserialize_with = "or_default")]
    custom_fields: Vec<Option<Reference>>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Reference {
    project_custom_field: Option<Definition>,
}

impl ThroughIssue {
    fn definitions(self) -> Vec<Definition> {
        let all = self.custom_fields.into_iter().flatten();
        all.filter_map(|r| r.project_custom_field)
            .filter(|d| !d.name.is_empty())
            .collect()
    }
}

/// The definitions of an issue's project as its own custom fields show them, which only needs read
/// access to the issue.
pub fn from_issue(c: &Client, id: &str) -> Result<Vec<Definition>> {
    let id = escape_segment(id);
    let path = format!("/api/issues/{id}?fields=customFields(projectCustomField({DEFINITION}))");
    let issue: ThroughIssue = get(c, &path, "adapter.wireIssueDefinitions")?;
    Ok(issue.definitions())
}

/// `from_issue` for any issue of the project; none when there is none to see. "project:" also
/// matches full names, so an issue of another project counts as none.
fn from_any_issue(c: &Client, short_name: &str) -> Result<Vec<Definition>> {
    let query = escape(&format!("project: {{{short_name}}}")).replace("%20", "+");
    let path = format!(
        "/api/issues?query={query}&fields=project(shortName),customFields(projectCustomField({DEFINITION}))&$top=1"
    );
    let found: Vec<Option<ThroughIssue>> = get(c, &path, "[]adapter.wireIssueDefinitions")?;
    let first = found.into_iter().next().flatten().unwrap_or_default();
    let own = first
        .project
        .as_ref()
        .is_some_and(|p| same_text(&p.short_name, short_name));
    Ok(if own { first.definitions() } else { vec![] })
}

/// The definitions as an issue shows them, for an account that cannot read the settings: issue `id`,
/// or any of the project.
pub fn borrowed(c: &Client, p: &Project, id: Option<&str>) -> Result<Vec<Definition>> {
    let got = match id {
        Some(id) => from_issue(c, id),
        None => from_any_issue(c, &p.short_name),
    };
    readable(got, p)
}

/// The users a project's user field accepts.
pub fn field_users(c: &Client, project: &str, field: &str) -> Result<Vec<User>> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Holder {
        bundle: Option<Bundle>,
    }
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct Bundle {
        #[serde(deserialize_with = "or_default")]
        aggregated_users: Vec<User>,
    }
    let (project, field) = (escape_segment(project), escape_segment(field));
    let path = format!("/api/admin/projects/{project}/customFields/{field}?fields={USERS}");
    let go = r#"struct { Bundle *struct { AggregatedUsers []customfields.User "json:\"aggregatedUsers\"" } "json:\"bundle\"" }"#;
    // Go decodes the answer first and its shape later, without naming the path.
    let got: Holder = get(c, &path, go).map_err(|f| {
        wrap(f, |why| match why.split_once(" response: json: ") {
            Some((_, shape)) => format!("json: {shape}"),
            None => why.into(),
        })
    })?;
    Ok(got.bundle.unwrap_or_default().aggregated_users)
}

/// What a field accepts: its values, or a group field's groups.
fn accepted(d: &Definition) -> &[String] {
    if d.kind == Kind::Group {
        d.groups.as_deref().unwrap_or_default()
    } else {
        &d.values
    }
}

/// Runs the command at `path`.
pub fn run(app: &App, _path: &str, p: &Parsed) -> Result<()> {
    p.exact_args(1, "expected one project short name, e.g. APP")?;
    let json = json_fields(p)?;
    let (c, _) = app.client()?;
    let project = find_project(&c, &p.args[0])?;
    let mut defs = from_settings(&c, &project, true)?;
    let settings = !defs.is_empty();
    if !settings {
        defs = borrowed(&c, &project, None)?;
        let short = &project.short_name;
        if defs.is_empty() {
            return Err(Fault::Other(format!(
                "cannot read the custom fields of project {short}: your account cannot read the project settings and no issue of it shows them"
            )));
        }
        warn(&format!(
            "your account cannot read the settings of project {short}; fields come from one of its issues, without defaults"
        ));
    }
    if let Some(names) = json {
        let mut out = vec![];
        json_list(&mut out, &defs, |out, d| {
            for (i, name) in names.iter().enumerate() {
                let sep = if i > 0 { ',' } else { '{' };
                out.extend(format!("{sep}\"{name}\":").as_bytes());
                let list = |out: &mut Vec<u8>, all: &[String]| {
                    json_list(out, all, |out, v| json_str(out, v));
                };
                match name.as_str() {
                    "id" => json_str(out, &d.id),
                    "name" => json_str(out, &d.name),
                    "type" => json_str(out, &d.field_type),
                    "bundle" => list(out, accepted(d)),
                    "required" => out.extend((!d.can_be_empty).to_string().as_bytes()),
                    _ if settings => list(out, &d.defaults),
                    _ => out.extend(b"null"),
                }
            }
            out.push(b'}');
        });
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    /// How many values a row lists.
    const MAX_SHOWN: usize = 8;
    let mut t = Table::new(&app.io, &["name", "type", "required", "default", "values"]);
    for d in &defs {
        t.cell(&d.name, Style::Bold);
        t.cell(&d.field_type, Style::Dim);
        t.cell(if d.can_be_empty { "" } else { "yes" }, Style::Plain);
        t.cell(&d.defaults.join(", "), Style::Plain);
        let values = accepted(d);
        let mut shown = values[..values.len().min(MAX_SHOWN)].join(", ");
        if values.len() > MAX_SHOWN {
            shown += &format!(", ... ({} more)", values.len() - MAX_SHOWN);
        }
        t.cell(&shown, Style::Plain);
    }
    print(&t.render())
}
