//! `ytrack issue link` and `ytrack issue unlink`.

use serde::Deserialize;

use super::super::{Ref, not_found, on_issue, parse_ref};
use super::{ask_issue, confirm_line, issue_path, same_service};
use crate::config::{App, Host};
use crate::fault::{Fault, Result, quoted, usage};
use crate::fields::wire::{json_text, or_default, pages, send};
use crate::flags::Parsed;
use crate::fold::same_text;
use crate::http::{Client, escape_segment};
use crate::issue::model::json_list;
use crate::output::{Style, Table, json_fields, json_str, print, sanitize, write_json};

const LINK_FIELDS: [&str; 5] = ["issue", "type", "phrase", "direction", "issues"];
const TYPE_FIELDS: [&str; 5] = ["id", "name", "sourceToTarget", "targetToSource", "directed"];
const TYPE_PROJECTION: &str = "id,name,sourceToTarget,targetToSource,directed,localizedName,localizedSourceToTarget,localizedTargetToSource";
const NO_TYPE: &str = "`--type` is required, e.g. --type 'depends on'; `ytrack issue link --list-types` lists the link types";

/// A link type. A directed one has a phrase for each end ("is required for" and "depends on"); an
/// undirected one has only the first. The localized names are what the instance's language shows.
#[derive(Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
struct LinkType {
    #[serde(deserialize_with = "or_default")]
    id: String,
    #[serde(deserialize_with = "or_default")]
    name: String,
    #[serde(deserialize_with = "or_default")]
    source_to_target: String,
    #[serde(deserialize_with = "or_default")]
    target_to_source: String,
    #[serde(deserialize_with = "or_default")]
    directed: bool,
    #[serde(deserialize_with = "or_default")]
    localized_name: String,
    #[serde(deserialize_with = "or_default")]
    localized_source_to_target: String,
    #[serde(deserialize_with = "or_default")]
    localized_target_to_source: String,
}

/// One end of a link type as seen from an issue: "<issue> <phrase> <other issue>".
#[derive(Clone, Debug, Default)]
struct End {
    /// The type's name.
    name: String,
    phrase: String,
    /// The phrase in the instance's language, or "".
    localized: String,
    /// OUTWARD from the link's source, INWARD from its target, BOTH without a direction.
    direction: String,
    /// The issue's collection of these links: the type's ID, with "s" for OUTWARD and "t" for
    /// INWARD.
    link: String,
}

impl LinkType {
    fn ends(&self) -> Vec<End> {
        let end = |phrase: &str, localized: &str, direction: &str, suffix: &str| End {
            name: self.name.clone(),
            phrase: phrase.into(),
            localized: localized.into(),
            direction: direction.into(),
            link: format!("{}{suffix}", self.id),
        };
        let (out, local) = (&self.source_to_target, &self.localized_source_to_target);
        if !self.directed {
            return vec![end(out, local, "BOTH", "")];
        }
        let (back, local_back) = (&self.target_to_source, &self.localized_target_to_source);
        vec![
            end(out, local, "OUTWARD", "s"),
            end(back, local_back, "INWARD", "t"),
        ]
    }
}

/// What a --type names.
#[derive(Debug)]
enum Match {
    /// The end, and whether it was named in the instance's language.
    One(End, bool),
    /// Several, described, one of them by a localized phrase.
    Several(Vec<String>),
    None,
}

/// Finds the end a phrase names, ignoring case. An undirected type answers to its name too; a
/// directed one does not, because its name does not say which way the link goes.
fn find_end(types: &[LinkType], phrase: &str) -> Match {
    let phrase = phrase.trim();
    let is = |s: &str| !s.is_empty() && same_text(s, phrase);
    let mut found = vec![];
    for t in types {
        for end in t.ends() {
            let own = is(&end.phrase) || !t.directed && is(&t.name);
            if own || is(&end.localized) || !t.directed && is(&t.localized_name) {
                found.push((end, !own));
            }
        }
    }
    if found.len() == 1 {
        return found
            .pop()
            .map_or(Match::None, |(end, alias)| Match::One(end, alias));
    }
    if !found.iter().any(|(_, alias)| *alias) {
        return Match::None;
    }
    let shown = |(end, alias): &(End, bool)| {
        let phrase = quoted(&end.phrase);
        if *alias {
            format!("{phrase} (shown as {})", quoted(&end.localized))
        } else {
            phrase
        }
    };
    Match::Several(found.iter().map(shown).collect())
}

fn link_types(c: &Client) -> Result<Vec<LinkType>> {
    let path = format!("/api/issueLinkTypes?fields={TYPE_PROJECTION}");
    pages(c, &path, "[]adapter.LinkType")
}

/// The phrase of each end, by the ID an activity's field has for it: the end 173-1t is $l1t. The
/// first letter is a capital, as activities on an English instance show it.
pub fn activity_phrases(c: &Client) -> Result<Vec<(String, String)>> {
    let types = link_types(c)?;
    let named = |end: End| {
        let id = end.link.split_once('-').map_or("", |(_, id)| id);
        let mut rest = end.phrase.chars();
        let first = rest.next()?;
        // A letter whose capital is several (ß) stays, as in Go.
        let mut upper = first.to_uppercase();
        let capital = upper.next().filter(|_| upper.next().is_none());
        let phrase = format!("{}{}", capital.unwrap_or(first), rest.as_str());
        Some((format!("$l{id}"), phrase))
    };
    Ok(types
        .iter()
        .flat_map(LinkType::ends)
        .filter_map(named)
        .collect())
}

/// The end --type names, or an error that lists what it can be.
fn resolve_type(c: &Client, phrase: &str) -> Result<End> {
    let types = link_types(c)?;
    let (typed, shown) = (phrase.trim(), quoted(phrase));
    match find_end(&types, phrase) {
        Match::One(end, alias) => {
            if alias {
                eprintln!(
                    "note: using link phrase {} for {} (its name in the instance's language)",
                    quoted(&end.phrase),
                    quoted(typed)
                );
            }
            return Ok(end);
        }
        Match::Several(all) => {
            return usage(format!(
                "--type {shown} names more than one link: {}; ytrack does not guess, so give the phrase as `ytrack issue link --list-types` lists it",
                all.join(" and ")
            ));
        }
        Match::None => {}
    }
    let mut valid = vec![];
    for t in &types {
        let phrases = t.ends().into_iter().map(|e| e.phrase);
        valid.extend(phrases.filter(|p| !p.is_empty()).map(|p| quoted(&p)));
        if !t.directed {
            valid.push(quoted(&t.name));
        }
    }
    let list = format!("\nValid --type values: {}", valid.join(", "));
    let named = |t: &&LinkType| {
        t.directed
            && (same_text(&t.name, typed)
                || !t.localized_name.is_empty() && same_text(&t.localized_name, typed))
    };
    match types.iter().find(named) {
        Some(t) => usage(format!(
            "{shown} is a directed link type; --type needs the phrase that says which way the link goes, {} or {}{list}",
            quoted(&t.target_to_source),
            quoted(&t.source_to_target)
        )),
        None => usage(format!("no single link type matches --type {shown}{list}")),
    }
}

/// Refuses --json fields that what is printed does not have.
fn check_json(json: Option<&Vec<String>>, fields: &[&str], what: &str) -> Result<()> {
    let bad = json
        .into_iter()
        .flatten()
        .find(|n| !fields.contains(&n.as_str()));
    match bad {
        None => Ok(()),
        Some(name) => usage(format!(
            "JSON field {} does not apply to {what}; use one of: {}",
            quoted(name),
            fields.join(", ")
        )),
    }
}

fn parse_refs(args: &[String]) -> Result<Vec<Ref>> {
    let refs = args
        .iter()
        .map(|a| parse_ref(a))
        .collect::<Result<Vec<Ref>>>()?;
    let host = service_url(&refs);
    let other = refs
        .iter()
        .map(|r| r.service_url.as_str())
        .find(|u| !u.is_empty() && !same_service(host, u));
    match other {
        None => Ok(refs),
        Some(url) => usage(format!(
            "issue URLs on different hosts ({host}, {url}); a link joins issues on one host"
        )),
    }
}

/// The service URL of the first issue given as a URL, or "".
fn service_url(refs: &[Ref]) -> &str {
    let mut urls = refs.iter().map(|r| r.service_url.as_str());
    urls.find(|u| !u.is_empty()).unwrap_or_default()
}

/// The first issue, on the host any of them names.
fn subject(refs: &[Ref]) -> Ref {
    Ref {
        id: refs[0].id.clone(),
        service_url: service_url(refs).into(),
    }
}

fn push_link(out: &mut Vec<u8>, names: &[String], issue: &str, end: &End, issues: &[String]) {
    for (i, name) in names.iter().enumerate() {
        let sep = if i > 0 { ',' } else { '{' };
        out.extend(format!("{sep}\"{name}\":").as_bytes());
        match name.as_str() {
            "issue" => json_str(out, issue),
            "type" => json_str(out, &end.name),
            "phrase" => json_str(out, &end.phrase),
            "direction" => json_str(out, &end.direction),
            _ => json_list(out, issues, |out, id| json_str(out, id)),
        }
    }
    out.push(b'}');
}

fn issues_path(issue: &str, link: &str) -> String {
    format!(
        "{}/links/{}/issues",
        issue_path(issue),
        escape_segment(link)
    )
}

pub fn link(app: &App, p: &Parsed) -> Result<()> {
    let json = json_fields(p)?;
    let (mut args, mut list) = (&p.args[..], p.on("list"));
    let (typed, types) = (p.changed("type"), p.on("list-types"));
    if args.len() == 2 && args[0] == "list" {
        // "list" is never an issue, and agents guess this verb: list, and name the real command.
        args = &args[1..];
        list = true;
        if !typed {
            eprintln!("note: the command is `ytrack issue link {}`", args[0]);
        }
    }
    if args.len() == 1 && !types && !typed {
        list = true;
    }
    if types {
        if list || typed || !args.is_empty() {
            return usage("`--list-types` takes no issue, `--list` or `--type`");
        }
        check_json(json.as_ref(), &TYPE_FIELDS, "--list-types")?;
        return list_types(app, p, json);
    }
    if list {
        if typed || args.len() != 1 {
            return usage(
                "`--list` takes one issue ID or URL and no `--type`, e.g. ytrack issue link APP-123 --list",
            );
        }
    } else {
        if args.len() < 2 {
            return usage(
                "expected an issue ID or URL and one or more target issues, e.g. APP-1 APP-2 --type 'depends on'; or --list or --list-types",
            );
        }
        if p.text("type").trim().is_empty() {
            return usage(NO_TYPE);
        }
    }
    check_json(json.as_ref(), &LINK_FIELDS, "a link")?;
    if list {
        let issue = parse_ref(&args[0])?;
        return on_issue(app, &issue, false, |c, host| {
            list_links(app, p, json.as_deref(), c, host, &issue.id)
        });
    }
    let refs = parse_refs(args)?;
    on_issue(app, &subject(&refs), true, |c, host| {
        let end = resolve_type(c, p.text("type"))?;
        let issue = &refs[0].id;
        let to = format!("{}?fields=id", issues_path(issue, &end.link));
        for target in &refs[1..] {
            let id = &target.id;
            let key = if id.starts_with(|c: char| c.is_ascii_digit()) {
                "id"
            } else {
                "idReadable"
            };
            let body = format!("{{\"{key}\":{}}}", json_text(id));
            send(c, "POST", &to, Some(&body)).map_err(|f| add_fault(c, host, f, issue, id))?;
        }
        changed(app, p, json.as_deref(), &end, &refs, "")
    })
}

/// Prints the links that were added or removed.
fn changed(
    app: &App,
    p: &Parsed,
    json: Option<&[String]>,
    end: &End,
    refs: &[Ref],
    what: &str,
) -> Result<()> {
    let (issue, rest) = (&refs[0].id, &refs[1..]);
    let targets: Vec<String> = rest.iter().map(|r| r.id.clone()).collect();
    if let Some(names) = json {
        let mut out = vec![];
        push_link(&mut out, names, issue, end, &targets);
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    let phrase = sanitize(&end.phrase, true);
    confirm_line(
        app,
        &format!("{what}{issue} {phrase} {}", targets.join(", ")),
    );
    Ok(())
}

/// YouTrack answers an unknown target with a 400 in the instance's language, so on a 400 the target
/// is looked up and a missing one is named.
fn add_fault(c: &Client, host: &Host, f: Fault, issue: &str, target: &str) -> Fault {
    if !matches!(f, Fault::Api { status: 400, .. }) {
        return not_found(f, c, host, &format!("{issue} or {target}"));
    }
    match ask_issue(c, &issue_path(target), None, &["idReadable".into()]) {
        Err(gone @ Fault::Api { status: 404, .. }) => not_found(gone, c, host, target),
        _ => f,
    }
}

fn list_links(
    app: &App,
    p: &Parsed,
    json: Option<&[String]>,
    c: &Client,
    host: &Host,
    issue: &str,
) -> Result<()> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct Wire {
        #[serde(deserialize_with = "or_default")]
        direction: String,
        #[serde(deserialize_with = "or_default")]
        link_type: LinkType,
        #[serde(deserialize_with = "or_default")]
        issues: Vec<Linked>,
    }
    let path = format!(
        "{}/links?fields=id,direction,linkType({TYPE_PROJECTION}),issues(idReadable)",
        issue_path(issue)
    );
    let all: Vec<Wire> =
        pages(c, &path, "[]adapter.wire").map_err(|f| not_found(f, c, host, issue))?;
    let links: Vec<(End, Vec<String>)> = all
        .into_iter()
        .filter(|w| !w.issues.is_empty())
        .map(|w| {
            let end = End {
                name: w.link_type.name,
                phrase: if w.direction == "INWARD" {
                    w.link_type.target_to_source
                } else {
                    w.link_type.source_to_target
                },
                direction: w.direction,
                ..End::default()
            };
            (end, w.issues.into_iter().map(|i| i.id_readable).collect())
        })
        .collect();
    if let Some(names) = json {
        let mut out = vec![];
        json_list(&mut out, &links, |out, (end, issues)| {
            push_link(out, names, issue, end, issues);
        });
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    if links.is_empty() {
        eprintln!("{issue} has no links");
        return Ok(());
    }
    let mut t = Table::new(&app.io, &["link", "issue"]);
    for (end, issues) in &links {
        for id in issues {
            t.cell(&end.phrase, Style::Dim);
            t.cell(id, Style::Bold);
        }
    }
    print(&t.render())
}

fn list_types(app: &App, p: &Parsed, json: Option<Vec<String>>) -> Result<()> {
    let (c, _) = app.client()?;
    let types = link_types(&c)?;
    if let Some(names) = json {
        let mut out = vec![];
        json_list(&mut out, &types, |out, t| {
            for (i, name) in names.iter().enumerate() {
                let sep = if i > 0 { ',' } else { '{' };
                out.extend(format!("{sep}\"{name}\":").as_bytes());
                match name.as_str() {
                    "id" => json_str(out, &t.id),
                    "name" => json_str(out, &t.name),
                    "sourceToTarget" => json_str(out, &t.source_to_target),
                    "targetToSource" => json_str(out, &t.target_to_source),
                    _ => out.extend(t.directed.to_string().as_bytes()),
                }
            }
            out.push(b'}');
        });
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    let mut table = Table::new(&app.io, &["name", "outward", "inward", "directed"]);
    for t in &types {
        table.cell(&t.name, Style::Bold);
        table.cell(&t.source_to_target, Style::Plain);
        table.cell(&t.target_to_source, Style::Plain);
        table.cell(&t.directed.to_string(), Style::Dim);
    }
    print(&table.render())
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Linked {
    #[serde(deserialize_with = "or_default")]
    id: String,
    #[serde(deserialize_with = "or_default")]
    id_readable: String,
}

pub fn unlink(app: &App, p: &Parsed) -> Result<()> {
    if p.args.len() < 2 {
        return usage(
            "expected an issue ID or URL and one or more target issues, e.g. APP-1 APP-2 --type 'depends on'",
        );
    }
    let json = json_fields(p)?;
    if p.text("type").trim().is_empty() {
        return usage(NO_TYPE);
    }
    let refs = parse_refs(&p.args)?;
    on_issue(app, &subject(&refs), true, |c, host| {
        let end = resolve_type(c, p.text("type"))?;
        let issue = &refs[0].id;
        let at = issues_path(issue, &end.link);
        let path = format!("{at}?fields=id,idReadable");
        let linked: Vec<Linked> =
            pages(c, &path, "[]adapter.LinkedIssue").map_err(|f| not_found(f, c, host, issue))?;
        // YouTrack removes a linked issue by its database ID. Every target is checked before any is
        // removed.
        let (mut ids, mut missing) = (vec![], vec![]);
        for target in refs[1..].iter().map(|r| r.id.as_str()) {
            let is = |l: &&Linked| same_text(&l.id_readable, target) || l.id == target;
            match linked.iter().find(is) {
                Some(l) => ids.push(&l.id),
                None => missing.push(target),
            }
        }
        if !missing.is_empty() {
            return Err(Fault::Other(format!(
                "no such link: {issue} {} {}; nothing was removed (see `ytrack issue link {issue} --list`)",
                sanitize(&end.phrase, true),
                missing.join(", ")
            )));
        }
        for id in ids {
            send(c, "DELETE", &format!("{at}/{}", escape_segment(id)), None)?;
        }
        changed(app, p, json.as_deref(), &end, &refs, "Removed link: ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link_type(id: &str, name: &str, out: &str, back: &str) -> LinkType {
        LinkType {
            id: id.into(),
            name: name.into(),
            source_to_target: out.into(),
            target_to_source: back.into(),
            directed: !back.is_empty(),
            ..LinkType::default()
        }
    }

    fn types() -> Vec<LinkType> {
        vec![
            link_type("173-0", "Relates", "relates to", ""),
            link_type("173-1", "Depend", "is required for", "depends on"),
            link_type("173-3", "Subtask", "parent for", "subtask of"),
        ]
    }

    #[test]
    fn given_a_phrase_it_finds_the_link_end_and_its_direction() {
        for (phrase, link, direction) in [
            ("depends on", "173-1t", "INWARD"),
            ("  IS REQUIRED FOR ", "173-1s", "OUTWARD"),
            ("subtask of", "173-3t", "INWARD"),
            ("relates to", "173-0", "BOTH"),
            ("relates", "173-0", "BOTH"),
        ] {
            match find_end(&types(), phrase) {
                Match::One(end, false) => {
                    assert_eq!((&*end.link, &*end.direction), (link, direction), "{phrase}");
                }
                other => panic!("{phrase}: {other:?}"),
            }
        }
    }

    #[test]
    fn given_a_directed_name_or_a_shared_phrase_it_finds_nothing() {
        for phrase in ["Depend", "Subtask", "blocks", ""] {
            assert!(
                matches!(find_end(&types(), phrase), Match::None),
                "{phrase}"
            );
        }
        let mut shared = types();
        shared.push(link_type("173-9", "Needs", "is needed by", "depends on"));
        assert!(matches!(find_end(&shared, "depends on"), Match::None));
    }

    #[test]
    fn given_a_localized_phrase_that_is_another_types_own_it_names_both() {
        let mut both = types();
        both[1].localized_target_to_source = "depende de".into();
        assert!(matches!(find_end(&both, "Depende de"), Match::One(_, true)));
        both.push(link_type("173-7", "Blocks", "blocks", "depende de"));
        match find_end(&both, "depende de") {
            Match::Several(all) => assert_eq!(
                all,
                ["\"depends on\" (shown as \"depende de\")", "\"depende de\""]
            ),
            other => panic!("{other:?}"),
        }
    }
}
