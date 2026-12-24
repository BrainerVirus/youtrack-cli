//! `ytrack issue vote`, `unvote`, `watch` and `unwatch`. The vote and the star are written through
//! the REST API, which does not depend on the instance's language, and read back.

use serde::Deserialize;

use super::super::{issue_url, not_found, on_issue, parse_ref};
use super::{ONE_ISSUE, done, issue_path};
use crate::config::{App, Config, Host, env};
use crate::fault::{Fault, Result};
use crate::fields::define::User;
use crate::fields::wire::{get, or_default, send, wrap};
use crate::flags::Parsed;
use crate::http::Client;
use crate::output::{json_fields, json_str, print, write_json};

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Voters {
    #[serde(deserialize_with = "or_default")]
    has_vote: bool,
    #[serde(deserialize_with = "or_default")]
    has_star: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct State {
    #[serde(deserialize_with = "or_default")]
    votes: i64,
    #[serde(deserialize_with = "or_default")]
    voters: Voters,
    #[serde(deserialize_with = "or_default")]
    watchers: Voters,
    #[serde(deserialize_with = "or_default")]
    reporter: User,
}

fn votes(c: &Client, id: &str) -> Result<State> {
    let path = format!(
        "{}?fields=idReadable,votes,voters(hasVote),reporter(login)",
        issue_path(id)
    );
    get(
        c,
        &path,
        r#"struct { IDReadable string "json:\"idReadable\""; Votes int "json:\"votes\""; Voters *struct { HasVote bool "json:\"hasVote\"" } "json:\"voters\""; Reporter *struct { Login string "json:\"login\"" } "json:\"reporter\"" }"#,
    )
}

fn star(c: &Client, id: &str) -> Result<State> {
    let path = format!(
        "{}?fields=idReadable,watchers(hasStar,issueWatchers(user(login,fullName),isStarred))",
        issue_path(id)
    );
    get(
        c,
        &path,
        r#"struct { IDReadable string "json:\"idReadable\""; Watchers *struct { HasStar bool "json:\"hasStar\""; IssueWatchers []struct { User *adapter.wireUser "json:\"user\""; IsStarred bool "json:\"isStarred\"" } "json:\"issueWatchers\"" } "json:\"watchers\"" }"#,
    )
}

/// The login of the account: the one `auth login` saved while its token is in use, else YouTrack's
/// answer.
fn current_login(c: &Client, host: &Host) -> Result<String> {
    if env("YTRACK_TOKEN").is_empty() {
        if let Ok(config) = Config::load() {
            if let Some(h) = config.host(&host.key).filter(|h| !h.user.is_empty()) {
                return Ok(h.user.clone());
            }
        }
    }
    current_user(c)
}

pub fn current_user(c: &Client) -> Result<String> {
    let path = "/api/users/me?fields=login,fullName";
    get(c, path, "customfields.User").map(|u: User| u.login)
}

/// Explains YouTrack's 400 to a vote, whose own text is in the user's language: nobody can vote for
/// an issue they reported.
fn refused(c: &Client, host: &Host, id: &str, f: Fault) -> Fault {
    let reporter = votes(c, id).map(|s| s.reporter.login).unwrap_or_default();
    let me = current_login(c, host).unwrap_or_default();
    let own = !reporter.is_empty() && reporter == me;
    wrap(f, |why| {
        if own {
            format!(
                "{why}\nnothing was changed: you reported {id}, and YouTrack does not let you vote for your own issue"
            )
        } else {
            format!("{why}\nnothing was changed; YouTrack refused the vote")
        }
    })
}

pub fn run(app: &App, path: &str, p: &Parsed) -> Result<()> {
    let (vote, on, said) = match path {
        "issue vote" => (true, true, "Voted for"),
        "issue unvote" => (true, false, "Removed your vote from"),
        "issue watch" => (false, true, "Starred"),
        "issue unwatch" => (false, false, "Unstarred"),
        _ => return Err(Fault::Other(format!("unknown command `ytrack {path}`"))),
    };
    p.exact_args(1, ONE_ISSUE)?;
    let json = json_fields(p)?;
    let issue = parse_ref(&p.args[0])?;
    let id = &issue.id;
    on_issue(app, &issue, true, |c, host| {
        let body = if vote {
            format!("{{\"voters\":{{\"hasVote\":{on}}}}}")
        } else {
            format!("{{\"watchers\":{{\"hasStar\":{on}}}}}")
        };
        let to = format!("{}?fields=id", issue_path(id));
        if let Err(f) = send(c, "POST", &to, Some(&body)) {
            return Err(match f {
                f @ Fault::Api { status: 400, .. } if vote && on => refused(c, host, id, f),
                f => not_found(f, c, host, id),
            });
        }
        let state = if vote { votes(c, id) } else { star(c, id) };
        let state = state.map_err(|f| not_found(f, c, host, id))?;
        let is_on = if vote {
            state.voters.has_vote
        } else {
            state.watchers.has_star
        };
        if is_on != on {
            return Err(Fault::Other(if vote {
                format!("YouTrack accepted the vote, but {id} did not change")
            } else {
                format!("YouTrack accepted the change, but the star on {id} did not change")
            }));
        }
        if let Some(names) = &json {
            let mut out = vec![];
            for (i, name) in names.iter().enumerate() {
                let sep = if i > 0 { ',' } else { '{' };
                out.extend(format!("{sep}\"{name}\":").as_bytes());
                match name.as_str() {
                    "issue" => json_str(&mut out, id),
                    "url" => json_str(&mut out, &issue_url(host, id)),
                    "votes" => out.extend(state.votes.to_string().as_bytes()),
                    _ => out.extend(is_on.to_string().as_bytes()),
                }
            }
            out.extend(b"}\n");
            return write_json(&app.io, p, &out);
        }
        let shown = match (vote, on) {
            (true, _) => state.votes.to_string(),
            (_, true) => "watching".into(),
            _ => "not watching".into(),
        };
        print(format!("{id}\t{shown}\n").as_bytes())?;
        done(app, &format!("{said} {id}"));
        Ok(())
    })
}
