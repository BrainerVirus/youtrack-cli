//! `ytrack issue comment` and its subcommands.

use serde::Deserialize;

use super::super::model::{User, json_list, json_object, json_time, json_user};
use super::super::{comment_url, not_found, not_found_as, on_issue, parse_ref};
use super::files::{Attachment, attachments_of};
use super::upload::{LocalFile, check_files, inline_refs, send_files};
use super::{ONE_ISSUE, issue_path, on_own_issue, pages, written};
use crate::config::{App, Host, warn};
use crate::editor::{Draft, Source};
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::http::{Client, escape_segment};
use crate::jq::{Escape, quote};
use crate::output::{Style, Table, json_fields, json_str, print, rfc3339, sanitize, write_json};
use crate::prompt::{self, Cancelled};

#[derive(Deserialize)]
pub struct Comment {
    id: Option<String>,
    text: Option<String>,
    pub author: Option<User>,
    pub created: Option<i64>,
    updated: Option<i64>,
    /// Set for a comment deleted in the web UI or by `delete`, which can still be read alone.
    deleted: Option<bool>,
    issue: Option<Owner>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owner {
    id_readable: Option<String>,
}

const FIELDS: &str = "id,text,author(login,fullName),created,updated,deleted";
/// The --json fields of a comment, sorted as they are written.
const JSON_FIELDS: [&str; 7] = [
    "attachments",
    "author",
    "created",
    "id",
    "text",
    "updated",
    "url",
];

impl Comment {
    fn id(&self) -> &str {
        self.id.as_deref().unwrap_or_default()
    }

    pub fn text(&self) -> &str {
        self.text.as_deref().unwrap_or_default()
    }

    /// The readable ID of its issue, which may have been named by its database ID.
    fn issue<'a>(&'a self, given: &'a str) -> &'a str {
        readable(self.issue.as_ref(), given)
    }

    /// Writes the fields `names`; `files` are those of the whole issue.
    fn export(
        &self,
        out: &mut Vec<u8>,
        names: &[String],
        host: &Host,
        issue: &str,
        files: &[Attachment],
    ) {
        json_object(out, names, |out, name| match name {
            "id" => json_str(out, self.id()),
            "text" => json_str(out, self.text()),
            "author" => json_user(out, self.author.as_ref()),
            "created" => json_time(out, self.created),
            "updated" => json_time(out, self.updated),
            "url" => json_str(out, &comment_url(host, issue, self.id())),
            _ => {
                let own = files.iter().filter(|a| a.comment() == self.id());
                json_list(out, own, |out, a| a.export(out));
            }
        });
    }
}

fn readable<'a>(owner: Option<&'a Owner>, given: &'a str) -> &'a str {
    let id = owner.and_then(|o| o.id_readable.as_deref());
    id.filter(|id| !id.is_empty()).unwrap_or(given)
}

/// Writes comments with every field.
pub fn export_all(
    out: &mut Vec<u8>,
    comments: &[Comment],
    host: &Host,
    issue: &str,
    files: &[Attachment],
) {
    let names = JSON_FIELDS.map(String::from);
    json_list(out, comments, |out, c| {
        c.export(out, &names, host, issue, files);
    });
}

/// An issue's comments from number `skip` on, oldest first, without the deleted ones: fewer than
/// `limit` (0 for all) may come back.
pub fn comments_of(c: &Client, issue: &str, skip: usize, limit: usize) -> Result<Vec<Comment>> {
    let path = format!("{}/comments?fields={FIELDS}", issue_path(issue));
    let mut all: Vec<Comment> = pages(c, &path, skip, limit)?;
    all.retain(|c| c.deleted != Some(true));
    Ok(all)
}

fn comment_path(issue: &str, comment: &str) -> String {
    format!("{}/comments/{}", issue_path(issue), escape_segment(comment))
}

/// Reads a comment, or changes it when there is a body.
fn one(c: &Client, issue: &str, comment: &str, body: Option<&str>) -> Result<Comment> {
    let path = format!(
        "{}?fields={FIELDS},issue(idReadable)",
        comment_path(issue, comment)
    );
    c.json(if body.is_some() { "POST" } else { "GET" }, &path, body)
}

fn text_body(text: &str) -> String {
    let mut out = String::from("{\"text\":");
    quote(&mut out, text, Escape::Html);
    out + "}"
}

fn no_comment(f: Fault, c: &Client, host: &Host, issue: &str, comment: &str) -> Fault {
    let key = &host.key;
    let msg =
        format!("comment {comment} not found on issue {issue} on {key} (or you cannot see it)");
    not_found_as(f, c, &msg)
}

fn comment_id(arg: &str) -> Result<&str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if arg
        .split_once('-')
        .is_some_and(|(a, b)| digits(a) && digits(b))
    {
        return Ok(arg);
    }
    usage(format!(
        "invalid comment ID {}: expected an ID such as 4-17 (see ytrack issue comment list)",
        quoted(arg)
    ))
}

/// `f` with another message; its status still decides the exit code.
fn reworded(f: Fault, msg: String) -> Fault {
    match f {
        Fault::Api { status, code, .. } => Fault::Api { status, code, msg },
        Fault::Auth(_) => Fault::Auth(msg),
        _ => Fault::Other(msg),
    }
}

/// Runs the command at `path`, "issue comment" or one below it.
pub fn run(app: &App, path: &str, p: &Parsed) -> Result<()> {
    match path.strip_prefix("issue comment ").unwrap_or("add") {
        "add" => {
            p.exact_args(1, ONE_ISSUE)?;
            add(app, p)
        }
        "list" => {
            p.exact_args(1, ONE_ISSUE)?;
            list(app, p)
        }
        name => {
            p.exact_args(
                2,
                "expected an issue ID or URL and a comment ID, e.g. APP-123 4-17",
            )?;
            match name {
                "edit" => edit(app, p),
                "delete" => delete(app, p),
                _ => restore(app, p),
            }
        }
    }
}

#[derive(Deserialize)]
struct Posted {
    id: Option<String>,
    issue: Option<Owner>,
}

/// Where a file of --attach ended up.
#[derive(Clone, Copy, PartialEq)]
enum State {
    Comment,
    /// On the issue only; the comment shows it when its text names it.
    Issue,
    /// Neither on the comment nor shown by it.
    Failed,
}

struct Placed<'a> {
    name: &'a str,
    /// "" for a file YouTrack did not keep.
    id: String,
    state: State,
    shown: bool,
}

fn add(app: &App, p: &Parsed) -> Result<()> {
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let source = Source::body(app, p)?;
    let paths = p.list("attach");
    let files = check_files(paths)?;
    let mut draft = None;
    let done = on_own_issue(app, &issue, |c, host| {
        let text = source.read("")?;
        if text.trim().is_empty() {
            return Err(Fault::Other(
                "the comment is empty; nothing was posted".into(),
            ));
        }
        if source.editor {
            draft = Draft::keep("the comment was not posted", &text);
        }
        let body = inline_refs(text, paths);
        let path = format!(
            "{}/comments?fields=id,issue(idReadable)",
            issue_path(&issue.id)
        );
        let made: Posted = c
            .json("POST", &path, Some(&text_body(&body)))
            .map_err(|f| not_found(f, c, host, &issue.id))?;
        draft = None;
        let made = Made {
            issue: readable(made.issue.as_ref(), &issue.id),
            id: made.id.as_deref().unwrap_or_default(),
            text: &body,
        };
        made.finish(app, p, c, host, &files, json.as_deref())
    });
    if let Some(draft) = draft {
        draft.tell();
    }
    done
}

/// A comment that was posted.
struct Made<'a> {
    issue: &'a str,
    id: &'a str,
    text: &'a str,
}

impl Made<'_> {
    /// Uploads the files, prints the comment and says where the files are.
    fn finish(
        &self,
        app: &App,
        p: &Parsed,
        c: &Client,
        host: &Host,
        files: &[LocalFile],
        json: Option<&[String]>,
    ) -> Result<()> {
        let url = comment_url(host, self.issue, self.id);
        let again = format!(
            "do not run the command again (the comment and its uploads exist); check with ytrack issue attachments {}",
            self.issue
        );
        let (placed, cause) = self.attach(c, files).map_err(|f| {
            let why = f.message();
            let msg = format!(
                "the comment was posted ({url}), but checking its attachments failed: {why}; {again}"
            );
            reworded(f, msg)
        })?;
        let named = |state: State, shown: bool| -> Vec<&str> {
            let is = |r: &&Placed| r.state == state && r.shown == shown;
            placed.iter().filter(is).map(|r| r.name).collect()
        };
        let lost: Vec<&str> = placed
            .iter()
            .filter(|r| r.state == State::Failed)
            .map(|r| r.name)
            .collect();
        if let Some(names) = json {
            let mut out = vec![];
            json_object(&mut out, names, |out, name| match name {
                "id" => json_str(out, self.id),
                "url" => json_str(out, &url),
                "issue" => json_str(out, self.issue),
                _ => json_list(out, &placed, |out, r| {
                    out.extend(b"{\"id\":");
                    json_str(out, &r.id);
                    out.extend(b",\"name\":");
                    json_str(out, r.name);
                    out.extend(match r.state {
                        State::Comment => &b",\"state\":\"comment\"}"[..],
                        State::Issue => b",\"state\":\"issue\"}",
                        State::Failed => b",\"state\":\"failed\"}",
                    });
                }),
            });
            out.push(b'\n');
            write_json(&app.io, p, &out)?;
        } else if lost.is_empty() {
            print(format!("{url}\n").as_bytes())?;
        }
        let issue = self.issue;
        let is_are = |names: &[&str]| if names.len() == 1 { "is" } else { "are" };
        let shown = named(State::Issue, true);
        if !shown.is_empty() {
            warn(&format!(
                "{} {} on the issue {issue}, not the comment; the comment shows {}",
                shown.join(", "),
                is_are(&shown),
                if shown.len() == 1 { "it" } else { "them" }
            ));
        }
        let listed = named(State::Issue, false);
        if !listed.is_empty() {
            warn(&format!(
                "{} {} on the issue {issue}, not the comment; see ytrack issue attachments {issue}",
                listed.join(", "),
                is_are(&listed)
            ));
        }
        if !lost.is_empty() {
            let why = if cause.is_empty() {
                String::new()
            } else {
                format!(" ({cause})")
            };
            return Err(Fault::Other(format!(
                "the comment was posted ({url}), but {} of {} files are neither on it nor shown by it: {}{why}; {again}; add them with ytrack issue attach {issue} <file>",
                lost.len(),
                placed.len(),
                lost.join(", ")
            )));
        }
        if !shown.is_empty() || !listed.is_empty() {
            warn(&again);
        }
        Ok(())
    }

    /// Uploads files to the comment, reads it back and tells where each one is and what went wrong
    /// with the uploads, "" for nothing. A file YouTrack kept nowhere goes up to the issue, where
    /// the comment's text finds it. Fails only when it cannot tell where the files are.
    fn attach<'f>(&self, c: &Client, files: &'f [LocalFile]) -> Result<(Vec<Placed<'f>>, String)> {
        if files.is_empty() {
            return Ok((vec![], String::new()));
        }
        let mut causes = vec![];
        let mut upload = |path: &str, files: &[LocalFile]| {
            send_files(c, path, files).unwrap_or_else(|f| {
                causes.push(f.message().to_string());
                vec![]
            })
        };
        let path = comment_path(self.issue, self.id);
        let mut kept = upload(&path, files);
        let mut seen = self.files(c)?;
        let has = |list: &[Attachment], name: &str| !id_of(list, name).is_empty();
        let lost = |f: &&LocalFile| !has(seen.attachments(), &f.name) && !has(&kept, &f.name);
        let retry: Vec<LocalFile> = files.iter().filter(lost).cloned().collect();
        if !retry.is_empty() {
            kept.extend(upload(&issue_path(self.issue), &retry));
            // The text finds a file only once it exists.
            seen = self.files(c)?;
        }
        let place = |f: &'f LocalFile| {
            let own = id_of(seen.attachments(), &f.name);
            let id = id_of(&kept, &f.name);
            let shown = own.is_empty() && seen.shows(id);
            let refers = self.text.contains(&format!("]({})", f.name));
            let (id, state) = match (own, id) {
                ("", "") => ("", State::Failed),
                ("", id) if shown || !refers => (id, State::Issue),
                ("", id) => (id, State::Failed),
                (own, _) => (own, State::Comment),
            };
            Placed {
                name: &f.name,
                id: id.into(),
                state,
                shown,
            }
        };
        Ok((files.iter().map(place).collect(), causes.join("\n")))
    }

    fn files(&self, c: &Client) -> Result<CommentFiles> {
        let path = format!(
            "{}?fields=attachments(id,name),textPreview",
            comment_path(self.issue, self.id)
        );
        c.json("GET", &path, None)
    }
}

/// The ID of the last file called `name`, "" for none.
fn id_of<'a>(list: &'a [Attachment], name: &str) -> &'a str {
    let found = list.iter().rev().find(|a| a.name() == name);
    found.map_or("", Attachment::id)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommentFiles {
    attachments: Option<Vec<Attachment>>,
    /// The text as YouTrack renders it.
    text_preview: Option<String>,
}

impl CommentFiles {
    fn attachments(&self) -> &[Attachment] {
        self.attachments.as_deref().unwrap_or_default()
    }

    /// Whether the text shows the file with this ID: an image carries its ID, and both an image
    /// and a link point at its address.
    fn shows(&self, id: &str) -> bool {
        let text = self.text_preview.as_deref().unwrap_or_default();
        !id.is_empty()
            && [
                format!("data-attachment-id=\"{id}\""),
                format!("/api/files/{id}?"),
                format!("/api/files/{id}\""),
            ]
            .iter()
            .any(|mark| text.contains(mark))
    }
}

fn list(app: &App, p: &Parsed) -> Result<()> {
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let Ok(limit) = usize::try_from(p.int("limit")) else {
        return usage(format!(
            "invalid --limit {}: use 0 or a positive number",
            p.int("limit")
        ));
    };
    let with_files = json
        .as_ref()
        .is_some_and(|names| names.iter().any(|n| n == "attachments"));
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Issue {
        id_readable: Option<String>,
        comments_count: Option<i64>,
    }
    let (host, id, comments, files) = on_issue(app, &issue, false, |c, host| {
        let missing = |f| not_found(f, c, host, &issue.id);
        let path = format!("{}?fields=idReadable,commentsCount", issue_path(&issue.id));
        let found: Issue = c.json("GET", &path, None).map_err(missing)?;
        let count = usize::try_from(found.comments_count.unwrap_or(0)).unwrap_or(0);
        let skip = if limit > 0 {
            count.saturating_sub(limit)
        } else {
            0
        };
        let comments = comments_of(c, &issue.id, skip, limit).map_err(missing)?;
        let files = if with_files {
            attachments_of(c, &issue.id).map_err(missing)?
        } else {
            vec![]
        };
        let id = found.id_readable.unwrap_or_default();
        Ok((host.clone(), id, comments, files))
    })?;
    if let Some(names) = json {
        let mut out = vec![];
        json_list(&mut out, &comments, |out, c| {
            c.export(out, &names, &host, &id, &files);
        });
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    if comments.is_empty() {
        eprintln!("{} has no comments", issue.id);
        return Ok(());
    }
    let mut t = Table::new(&app.io, &["id", "author", "created", "text"]);
    for c in &comments {
        t.cell(c.id(), Style::Dim);
        t.cell(written(c.author.as_ref()), Style::Bold);
        t.cell(&c.created.map(rfc3339).unwrap_or_default(), Style::Plain);
        t.cell(c.text(), Style::Plain);
    }
    print(&t.render())
}

fn edit(app: &App, p: &Parsed) -> Result<()> {
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let id = comment_id(&p.args[1])?;
    let source = Source::body(app, p)?;
    let mut draft = None;
    let done = on_own_issue(app, &issue, |c, host| {
        let missing = |f| no_comment(f, c, host, &issue.id, id);
        // Read first: the editor opens on its text, and a missing comment fails before the user
        // writes anything.
        let mut comment = one(c, &issue.id, id, None).map_err(missing)?;
        if comment.deleted == Some(true) {
            return Err(Fault::Other(format!(
                "comment {id} on {} is deleted",
                issue.id
            )));
        }
        let text = source.read(comment.text())?;
        if text.trim().is_empty() {
            return Err(Fault::Other(
                "the new text is empty; the comment was not changed".into(),
            ));
        }
        if text == comment.text() {
            warn("the text is unchanged; nothing was sent");
        } else {
            if source.editor {
                draft = Draft::keep("the comment was not changed", &text);
            }
            comment = one(c, &issue.id, id, Some(&text_body(&text))).map_err(missing)?;
            draft = None;
        }
        let of = comment.issue(&issue.id);
        if let Some(names) = &json {
            let mut out = vec![];
            comment.export(&mut out, names, host, of, &[]);
            out.push(b'\n');
            return write_json(&app.io, p, &out);
        }
        print(format!("{}\n", comment_url(host, of, comment.id())).as_bytes())
    });
    if let Some(draft) = draft {
        draft.tell();
    }
    done
}

/// Text on one line, at most 60 characters, for a question.
fn excerpt(text: &str) -> String {
    let line = sanitize(text, true);
    let line = line.trim();
    if line.chars().count() <= 60 {
        return line.into();
    }
    let cut: String = line.chars().take(59).collect();
    format!("{}…", cut.trim())
}

/// Says which permission a refused delete or restore needs.
fn forbidden(f: Fault, msg: &str) -> Fault {
    match &f {
        Fault::Api {
            status: 403,
            msg: why,
            ..
        } => {
            let msg = format!("{msg} ({why})");
            reworded(f, msg)
        }
        _ => f,
    }
}

const OWN_OR_NOT: &str = "needs the Delete Comment permission for your own comment, Delete Not Own Comment for someone else's";

/// Prints what became of a comment.
fn outcome(
    app: &App,
    p: &Parsed,
    json: Option<&[String]>,
    comment: &str,
    issue: &str,
    (deleted, permanent): (bool, bool),
    said: &str,
) -> Result<()> {
    if let Some(names) = json {
        let mut out = vec![];
        json_object(&mut out, names, |out, name| match name {
            "id" => json_str(out, comment),
            "issue" => json_str(out, issue),
            "deleted" => out.extend(deleted.to_string().as_bytes()),
            _ => out.extend(permanent.to_string().as_bytes()),
        });
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    super::done(app, said);
    Ok(())
}

fn delete(app: &App, p: &Parsed) -> Result<()> {
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let id = comment_id(&p.args[1])?;
    let permanent = p.on("permanent");
    if !p.on("yes") && !app.io.can_prompt() {
        return usage("`--yes` is required to delete a comment when not running interactively");
    }
    on_own_issue(app, &issue, |c, host| {
        let given = &issue.id;
        let missing = |f| no_comment(f, c, host, given, id);
        if !p.on("yes") {
            let comment = one(c, given, id, None).map_err(missing)?;
            let by = match &comment.author {
                Some(_) => format!(" by {}", written(comment.author.as_ref())),
                None => String::new(),
            };
            let what = format!(
                "comment {} on {given}{by}, {}",
                comment.id(),
                quoted(&excerpt(comment.text()))
            );
            let question = if permanent {
                format!("Permanently delete {what}, with its files? This cannot be undone.")
            } else {
                format!("Delete {what}? It can be restored.")
            };
            match prompt::terminal().confirm(&question)? {
                Ok(true) => {}
                Ok(false) | Err(Cancelled) => return Err(Fault::Cancelled),
            }
        }
        let json = json.as_deref();
        if permanent {
            let path = comment_path(given, id);
            c.call("DELETE", &path, None).map_err(|f| {
                let msg = format!("cannot permanently delete comment {id} on {given}: you lack the right to delete comments permanently; delete it without --permanent, which hides it and can be undone");
                forbidden(missing(f), &msg)
            })?;
            let said = format!("Permanently deleted comment {id} from {given}");
            return outcome(app, p, json, id, given, (true, true), &said);
        }
        let comment = one(c, given, id, Some("{\"deleted\":true}")).map_err(|f| {
            let msg = format!("cannot delete comment {id} on {given}: deleting {OWN_OR_NOT}");
            forbidden(missing(f), &msg)
        })?;
        let of = comment.issue(given);
        let said = format!("Deleted comment {id} from {of}");
        outcome(app, p, json, id, of, (true, false), &said)
    })
}

fn restore(app: &App, p: &Parsed) -> Result<()> {
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let id = comment_id(&p.args[1])?;
    on_own_issue(app, &issue, |c, host| {
        let given = &issue.id;
        let comment = one(c, given, id, Some("{\"deleted\":false}")).map_err(|f| {
            let msg = format!("cannot restore comment {id} on {given}: restoring {OWN_OR_NOT}");
            forbidden(no_comment(f, c, host, given, id), &msg)
        })?;
        let of = comment.issue(given);
        let deleted = comment.deleted == Some(true);
        let said = format!("Restored comment {id} on {of}");
        outcome(app, p, json.as_deref(), id, of, (deleted, false), &said)
    })
}
