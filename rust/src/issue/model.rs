//! Issues and their custom fields: the fields= projection, decoding and JSON export.

use serde::Deserialize;
use serde_json::value::RawValue;

use super::issue_url;
use crate::config::Host;
use crate::output::{json_str, rfc3339};
use crate::worktime::plain_period;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct User {
    pub login: Option<String>,
    pub full_name: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Named {
    pub name: Option<String>,
    pub short_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireField<'a> {
    #[serde(rename = "$type", default)]
    pub wire: String,
    #[serde(default)]
    pub name: String,
    #[serde(borrow, default)]
    pub value: Option<&'a RawValue>,
    #[serde(default)]
    pub project_custom_field: Option<ProjectField>,
}

#[derive(Deserialize)]
pub struct ProjectField {
    pub field: Option<FieldInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldInfo {
    pub field_type: Option<FieldType>,
}

#[derive(Deserialize)]
pub struct FieldType {
    pub id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", bound(deserialize = "'de: 'a"))]
pub struct Issue<'a> {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub id_readable: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub project: Option<Named>,
    #[serde(default)]
    pub reporter: Option<User>,
    pub created: Option<i64>,
    pub updated: Option<i64>,
    pub resolved: Option<i64>,
    #[serde(default)]
    pub tags: Option<Vec<Named>>,
    #[serde(borrow, default)]
    pub custom_fields: Option<Vec<WireField<'a>>>,
    pub comments_count: Option<i64>,
}

/// One custom field value.
pub enum Value {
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
pub struct Field {
    pub kind: &'static str,
    pub multi: bool,
    pub values: Vec<Value>,
}

pub fn kind_of(wire: &str) -> &'static str {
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
pub struct WirePeriod {
    #[serde(default)]
    pub id: Option<String>,
    pub minutes: i64,
    pub presentation: Option<String>,
}

#[derive(Deserialize)]
pub struct WireText {
    pub text: Option<String>,
}

pub fn decode_value(kind: &str, raw: &str) -> Option<Option<Value>> {
    Some(Some(match kind {
        "user" => serde_json::from_str::<User>(raw)
            .ok()
            .filter(|u| u.login.is_some())
            .map(Value::Person)?,
        "period" => serde_json::from_str::<WirePeriod>(raw).ok().map(|p| {
            let (id, shown) = (p.id.unwrap_or_default(), p.presentation.unwrap_or_default());
            Value::Period(p.minutes, plain_period(&id, &shown, p.minutes))
        })?,
        "date" => Value::Date(raw.parse().ok()?),
        "datetime" => Value::Moment(raw.parse().ok()?),
        "text" => {
            return serde_json::from_str::<WireText>(raw)
                .ok()
                .map(|t| t.text.map(Value::Named));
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
    pub fn is_date_time(&self) -> bool {
        let info = self
            .project_custom_field
            .as_ref()
            .and_then(|p| p.field.as_ref())
            .and_then(|f| f.field_type.as_ref());
        info.and_then(|t| t.id.as_deref()) == Some("date and time")
    }

    pub fn decode(&self) -> Field {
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

    pub fn text(&self) -> String {
        self.decode()
            .values
            .iter()
            .map(Value::text)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl User {
    pub fn export(&self, out: &mut Vec<u8>) {
        out.extend(b"{\"fullName\":");
        json_str(out, self.full_name.as_deref().unwrap_or_default());
        out.extend(b",\"login\":");
        json_str(out, self.login.as_deref().unwrap_or_default());
        out.push(b'}');
    }
}

impl Value {
    pub fn text(&self) -> String {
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

    pub fn export(&self, out: &mut Vec<u8>) {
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
pub fn json_list<T>(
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

/// Writes a JSON object with the keys `names`.
pub fn json_object(out: &mut Vec<u8>, names: &[String], mut each: impl FnMut(&mut Vec<u8>, &str)) {
    out.push(b'{');
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        // Field names need no escaping.
        out.push(b'"');
        out.extend(name.as_bytes());
        out.extend(b"\":");
        each(out, name);
    }
    out.push(b'}');
}

pub fn json_number(out: &mut Vec<u8>, n: Option<i64>) {
    out.extend(n.unwrap_or(0).to_string().as_bytes());
}

/// Writes a time in RFC 3339, or null.
pub fn json_time(out: &mut Vec<u8>, ms: Option<i64>) {
    match ms {
        Some(ms) => json_str(out, &rfc3339(ms)),
        None => out.extend(b"null"),
    }
}

/// Writes a user's login and full name, or null.
pub fn json_user(out: &mut Vec<u8>, user: Option<&User>) {
    match user {
        Some(u) => u.export(out),
        None => out.extend(b"null"),
    }
}

impl Issue<'_> {
    /// How many comments it has; a count below zero is none.
    pub fn comment_total(&self) -> usize {
        usize::try_from(self.comments_count.unwrap_or(0)).unwrap_or(0)
    }

    pub fn field(&self, name: &str) -> Option<&WireField<'_>> {
        self.custom_fields.as_ref()?.iter().find(|f| f.name == name)
    }

    pub fn field_text(&self, name: &str) -> String {
        self.field(name).map(WireField::text).unwrap_or_default()
    }

    pub fn assignee(&self) -> Option<User> {
        let f = self.field("Assignee")?.decode();
        match f.values.into_iter().next() {
            Some(Value::Person(u)) if !f.multi => Some(u),
            _ => None,
        }
    }

    /// Writes the attribute `name` as JSON.
    pub fn export(&self, name: &str, host: &Host, out: &mut Vec<u8>) {
        let text =
            |out: &mut Vec<u8>, s: &Option<String>| json_str(out, s.as_deref().unwrap_or_default());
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
            "assignee" => json_user(out, self.assignee().as_ref()),
            "reporter" => json_user(out, self.reporter.as_ref()),
            "created" => json_time(out, self.created),
            "updated" => json_time(out, self.updated),
            "resolved" => json_time(out, self.resolved),
            "tags" => json_list(out, self.tags.iter().flatten(), |out, t| text(out, &t.name)),
            "url" => {
                let id = self.id_readable.as_deref().unwrap_or_default();
                json_str(out, &issue_url(host, id));
            }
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
    ("commentsCount", "commentsCount"),
];

/// The fields= projection for attribute names, in a fixed order, plus the customFields= filters.
pub fn projection(attrs: &[String]) -> (String, String) {
    let has = |name: &str| attrs.iter().any(|a| a == name);
    let mut parts: Vec<&str> = vec![];
    for (name, wire) in ATTRS {
        if has(name) && !parts.contains(wire) {
            parts.push(wire);
        }
    }
    let mut filters = String::new();
    if has("customFields") {
        parts.push("customFields(name,projectCustomField(field(fieldType(id))),value(name,login,fullName,id,minutes,presentation,text))");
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
