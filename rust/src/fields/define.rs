//! A project's custom field: what has to be known to write a value to it.

use serde::Deserialize;
use serde_json::value::RawValue;

use super::wire::or_default;

/// The fields= projection of a `Definition`. It leaves out the users of user fields, which can be
/// many; `USERS` reads them for one field. localizedName is the name the instance's language shows
/// for a built-in field or value; it is accepted as an alias, and the name itself is written.
pub const DEFINITION: &str = "id,canBeEmpty,field(name,localizedName,fieldType(id)),bundle(values(name,localizedName,archived),groups(name))";
pub const USERS: &str = "bundle(aggregatedUsers(login,fullName,email))";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Enum,
    State,
    User,
    Group,
    Version,
    Build,
    Owned,
    Period,
    Date,
    DateTime,
    Text,
    /// A string, integer or float.
    Simple,
    Unknown,
}

impl Kind {
    /// The kind of a field type ID without its [1] or [*].
    fn of(base: &str) -> Kind {
        match base {
            "enum" => Kind::Enum,
            "state" => Kind::State,
            "user" => Kind::User,
            "group" => Kind::Group,
            "version" => Kind::Version,
            "build" => Kind::Build,
            "ownedField" => Kind::Owned,
            "period" => Kind::Period,
            "date" => Kind::Date,
            "date and time" => Kind::DateTime,
            "integer" | "float" | "string" => Kind::Simple,
            "text" => Kind::Text,
            _ => Kind::Unknown,
        }
    }

    /// The IssueCustomField $type of a field with one value and with several, "" for a kind that
    /// cannot have several.
    pub fn wire_types(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Kind::Enum => ("SingleEnumIssueCustomField", "MultiEnumIssueCustomField"),
            Kind::State => ("StateIssueCustomField", ""),
            Kind::User => ("SingleUserIssueCustomField", "MultiUserIssueCustomField"),
            Kind::Group => ("SingleGroupIssueCustomField", "MultiGroupIssueCustomField"),
            Kind::Version => (
                "SingleVersionIssueCustomField",
                "MultiVersionIssueCustomField",
            ),
            Kind::Build => ("SingleBuildIssueCustomField", "MultiBuildIssueCustomField"),
            Kind::Owned => ("SingleOwnedIssueCustomField", "MultiOwnedIssueCustomField"),
            Kind::Period => ("PeriodIssueCustomField", ""),
            Kind::Date => ("DateIssueCustomField", ""),
            Kind::DateTime | Kind::Simple => ("SimpleIssueCustomField", ""),
            Kind::Text => ("TextIssueCustomField", ""),
            Kind::Unknown => return None,
        })
    }
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct User {
    #[serde(deserialize_with = "or_default")]
    pub login: String,
    #[serde(deserialize_with = "or_default")]
    pub full_name: String,
    #[serde(deserialize_with = "or_default")]
    pub email: String,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(from = "Wire")]
pub struct Definition {
    pub id: String,
    pub name: String,
    /// The field's name in the instance's language, or "".
    pub localized_name: String,
    /// YouTrack's field type ID, such as "enum[1]" or "date and time".
    pub field_type: String,
    pub kind: Kind,
    pub multi: bool,
    pub can_be_empty: bool,
    /// The names of the bundle's elements that are not archived. Archived ones cannot be set.
    pub values: Vec<String>,
    pub archived: Vec<String>,
    /// Pairs of a value's name and its name in the instance's language.
    pub localized: Vec<(String, String)>,
    /// None when YouTrack did not send them.
    pub groups: Option<Vec<String>>,
    /// The names (logins of users) a new issue gets, when asked for.
    pub defaults: Vec<String>,
    /// The users a user field accepts, once they were asked for.
    pub users: Option<Vec<User>>,
    /// Whether YouTrack sent the bundle's values, even none: an empty bundle then refuses a value
    /// instead of passing it on.
    pub values_read: bool,
}

impl Definition {
    pub fn needs_users(&self) -> bool {
        self.kind == Kind::User && self.users.is_none()
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Wire {
    #[serde(deserialize_with = "or_default")]
    id: String,
    #[serde(deserialize_with = "or_default")]
    can_be_empty: bool,
    #[serde(deserialize_with = "or_default")]
    field: WireField,
    bundle: Option<WireBundle>,
    default_values: Option<Box<RawValue>>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct WireField {
    #[serde(deserialize_with = "or_default")]
    name: String,
    #[serde(deserialize_with = "or_default")]
    localized_name: String,
    #[serde(deserialize_with = "or_default")]
    field_type: WireType,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WireType {
    #[serde(deserialize_with = "or_default")]
    id: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WireBundle {
    values: Option<Vec<Option<Element>>>,
    groups: Option<Vec<Option<Element>>>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Element {
    #[serde(deserialize_with = "or_default")]
    name: String,
    #[serde(deserialize_with = "or_default")]
    localized_name: String,
    #[serde(deserialize_with = "or_default")]
    archived: bool,
    #[serde(deserialize_with = "or_default")]
    login: String,
}

/// Default values come as a list, or as one object from some YouTrack versions.
fn defaults(raw: &str) -> Vec<String> {
    let all: Vec<Option<Element>> = serde_json::from_str(raw)
        .or_else(|_| serde_json::from_str(raw).map(|one| vec![one]))
        .unwrap_or_default();
    all.into_iter()
        .flatten()
        .map(|e| if e.name.is_empty() { e.login } else { e.name })
        .filter(|n| !n.is_empty())
        .collect()
}

impl From<Wire> for Definition {
    fn from(w: Wire) -> Definition {
        let field_type = w.field.field_type.id;
        let (base, multi) = match field_type.strip_suffix("[*]") {
            Some(base) => (base, true),
            None => (field_type.as_str(), false),
        };
        let kind = Kind::of(base.strip_suffix("[1]").unwrap_or(base));
        let bundle = w.bundle.unwrap_or_default();
        let values_read = bundle.values.is_some();
        let (mut values, mut archived, mut localized) = (vec![], vec![], vec![]);
        for v in bundle.values.into_iter().flatten() {
            let v = v.unwrap_or_default();
            if !v.localized_name.is_empty() && v.localized_name != v.name {
                localized.push((v.name.clone(), v.localized_name));
            }
            if v.archived {
                archived.push(v.name);
            } else {
                values.push(v.name);
            }
        }
        let names = |all: Vec<Option<Element>>| {
            let names = all.into_iter().map(|g| g.unwrap_or_default().name);
            names.collect()
        };
        Definition {
            id: w.id,
            name: w.field.name,
            localized_name: w.field.localized_name,
            kind,
            multi,
            field_type,
            can_be_empty: w.can_be_empty,
            values,
            archived,
            localized,
            groups: bundle.groups.map(names),
            defaults: w.default_values.map_or(vec![], |raw| defaults(raw.get())),
            users: None,
            values_read,
        }
    }
}
