//! The logged-in hosts, the keyring, and what each host answers.

use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::{Check, Status};
use crate::config::{App, Config, Host, Resolution, Store, env, request_timeout, suggestable};
use crate::fault::{Fault, Result};
use crate::http::{Client, Response, decode, go_duration, now_ms};
use crate::keyring;

/// The limit of each request without $YTRACK_TIMEOUT.
const TIMEOUT: Duration = Duration::from_secs(5);
/// The clock difference to a host that is worth a warning.
const MAX_SKEW_MS: i64 = 2 * 60 * 1000;

/// Checks the logins, the default host, the host of this folder and the keyring, then asks every
/// host in view at the same time. One that `auth paths` ties to other folders is neither asked nor
/// named, unless `all_hosts` or --host says so.
pub fn check(
    app: &App,
    c: &Config,
    all_hosts: bool,
    checks: &mut Vec<Check>,
    people: &mut Vec<String>,
) {
    let active = app.resolve_host(c, "");
    let keys = c.host_keys();
    let mut shown = keys.clone();
    if !all_hosts {
        shown = suggestable(c, &keys);
        if let Ok((h, _)) = &active
            && c.host(&h.key).is_some()
            && !shown.contains(&h.key)
        {
            shown.push(h.key.clone());
            shown.sort();
        }
    }
    // $YTRACK_TOKEN with a host that is not logged in is a login too.
    let named = active.as_ref().ok().map(|(h, _)| h);
    let from_env = named.filter(|h| !env("YTRACK_TOKEN").is_empty() && c.host(&h.key).is_none());
    checks.push(logins(&keys, &shown, from_env));
    checks.push(default_host(c, &keys, &shown));
    checks.push(folder(&keys, &active));
    checks.push(keyring_answers(c, &shown));

    let mut targets: Vec<Host> = vec![];
    if app.host_flag.is_empty() {
        targets.extend(shown.iter().filter_map(|k| c.host(k)).map(|h| {
            Host::parse(&h.url).unwrap_or_else(|_| Host {
                url: h.url.clone(),
                key: h.key.clone(),
            })
        }));
        targets.extend(from_env.cloned());
    } else {
        targets.extend(named.cloned());
    }
    let timeout = request_timeout().unwrap_or(TIMEOUT);
    std::thread::scope(|threads| {
        let mut asked = vec![];
        for host in targets {
            let found = match &active {
                Ok((h, why)) if h.key == host.key => app.resolve_token(c, &host, why),
                _ => Store::new(c).get(&host.key),
            };
            let first = token(&host.key, &found);
            let token = found.map(|(token, _)| token).unwrap_or_default();
            let anonymous = token.is_empty();
            let mut client = app.client_within(&host, token, String::new(), timeout);
            // Time for every attempt and the longest waits between them, for each request: a slow
            // answer never leaves a later check less than its full limit.
            client.budget = Some(
                timeout
                    .saturating_mul(3)
                    .saturating_add(Duration::from_millis(1500)),
            );
            asked.push((first, threads.spawn(move || ask(&host, &client, anonymous))));
        }
        for (first, thread) in asked {
            checks.push(first);
            if let Ok((answers, who)) = thread.join() {
                checks.extend(answers);
                people.extend(who);
            }
        }
    });
}

fn logins(keys: &[String], shown: &[String], from_env: Option<&Host>) -> Check {
    const ID: &str = "hosts.configured";
    if keys.is_empty() {
        return match from_env {
            Some(h) => {
                let summary = format!("no host logged in; using {} with YTRACK_TOKEN", h.key);
                Check::pass(ID, summary)
            }
            None => Check::fail(ID, "no YouTrack host is logged in", "ytrack auth login"),
        };
    }
    let mut summary = if shown.is_empty() {
        "no logged-in host is meant for this folder".into()
    } else {
        format!("{} logged-in host(s): {}", shown.len(), shown.join(", "))
    };
    let hidden = keys.len() - shown.len();
    if hidden > 0 {
        summary += &format!(
            "; {hidden} more tied to other folders by `auth paths`, not shown here (`ytrack \
             doctor --all-hosts` checks them)"
        );
    }
    Check::pass(ID, summary)
}

fn default_host(c: &Config, keys: &[String], shown: &[String]) -> Check {
    const ID: &str = "hosts.default";
    let name = &c.default_host;
    if keys.is_empty() {
        return Check::pass(ID, "no default host (none logged in)");
    }
    if name.is_empty() {
        let fix = "ytrack auth switch --host <host>";
        return Check::warn(ID, "no default host is set", fix);
    }
    if c.host(name).is_none() {
        return Check::fail(
            ID,
            format!("the default host {name} is not logged in"),
            format!("ytrack auth switch --host <host>, or ytrack auth login --host {name}"),
        );
    }
    if !shown.contains(name) {
        let summary = "the default host is tied to other folders (not named here)";
        return Check::pass(ID, summary);
    }
    Check::pass(ID, format!("default host: {name}"))
}

/// The host this folder uses, and why.
fn folder(keys: &[String], active: &Result<(Host, Resolution)>) -> Check {
    const ID: &str = "hosts.folder";
    match active {
        Err(_) if keys.is_empty() => Check::pass(ID, "no host for this folder (none logged in)"),
        Err(e) => {
            let fix = if e.message().contains("differ only by case") {
                "remove one of the two paths with `ytrack auth paths --remove`"
            } else {
                "ytrack auth login, or fix the paths `ytrack auth paths` lists"
            };
            let why = format!("cannot pick a host for this folder: {}", e.message());
            Check::fail(ID, why, fix)
        }
        Ok((host, why)) => {
            let mut summary = format!("this folder uses {}, chosen {}", host.key, why.why());
            if why.source == "default" && keys.len() > 1 {
                summary += " (no `auth paths` match this folder)";
            }
            Check::pass(ID, summary)
        }
    }
}

/// Reads an entry that does not exist, which a working keyring says.
fn keyring_answers(c: &Config, shown: &[String]) -> Check {
    const ID: &str = "keyring";
    let Err(e) = keyring::get("doctor-probe.invalid") else {
        return Check::pass(ID, "the OS keyring answers");
    };
    let mut check = Check::warn(
        ID,
        format!("the OS keyring does not answer: {e}"),
        "unlock or start your keyring (Secret Service on Linux: gnome-keyring or KeePassXC), or \
         log in with `ytrack auth login --insecure-storage`",
    );
    let needed = |k: &String| c.host(k).is_some_and(|h| h.storage != "file");
    if shown.iter().any(needed) {
        check.status = Status::Fail;
    }
    check
}

/// Where a host's token comes from.
fn token(key: &str, found: &Result<(String, &'static str)>) -> Check {
    let id = format!("token@{key}");
    let summary = match found {
        Err(e) => {
            let why = format!("cannot read the token: {}", e.message());
            let fix = format!(
                "unlock your OS keyring, or log in again with `ytrack auth login --host {key}`"
            );
            return Check::fail(id, why, fix);
        }
        Ok((token, _)) if token.is_empty() => {
            let fix = format!("ytrack auth login --host {key}");
            return Check::fail(id, "no token stored", fix);
        }
        Ok((_, "YTRACK_TOKEN")) => "token from YTRACK_TOKEN (overrides the stored one)",
        Ok((_, "file")) => "token from credentials.yml (plain file, saved with --insecure-storage)",
        Ok(_) => "token from the OS keyring",
    };
    Check::pass(id, summary)
}

#[derive(Deserialize)]
struct Instance {
    version: Option<String>,
    build: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    login: Option<String>,
    full_name: Option<String>,
}

#[derive(Deserialize)]
struct Profile {
    locale: Option<Locale>,
}

#[derive(Deserialize, Default)]
struct Locale {
    locale: Option<String>,
    name: Option<String>,
}

fn get(client: &Client, path: &str) -> Result<Response> {
    client.send("GET", path, &vec![], None)
}

/// The JSON of a successful answer.
fn read<T: DeserializeOwned>(client: &Client, path: &str, r: Response) -> Result<T> {
    client.check(&r)?;
    decode(path, &client.whole(r, "GET", path)?, &mut vec![])
}

/// Why a request failed; one that ran out of time names the limit.
fn reason(f: &Fault, timeout: Duration) -> String {
    match f {
        Fault::Other(msg) if msg.ends_with(" (YTRACK_TIMEOUT)") => {
            format!("no answer within {} (YTRACK_TIMEOUT)", go_duration(timeout))
        }
        f => f.message().into(),
    }
}

fn is_cloud(key: &str) -> bool {
    let name = key.split('/').next().unwrap_or_default().to_lowercase();
    name.ends_with(".youtrack.cloud") || name.ends_with(".myjetbrains.com")
}

/// "YouTrack Server 2025.3 (build 1)", or as much of it as the host says.
fn version(key: &str, i: &Instance) -> String {
    let edition = edition(key);
    let build = i.build.as_deref().unwrap_or_default();
    match (i.version.as_deref().unwrap_or_default(), build) {
        ("", _) => format!("{edition}, version not reported"),
        (version, "") => format!("{edition} {version}"),
        (version, build) => format!("{edition} {version} (build {build})"),
    }
}

fn edition(key: &str) -> &'static str {
    if is_cloud(key) {
        "YouTrack Cloud"
    } else {
        "YouTrack Server"
    }
}

/// Asks a host for its version, which needs no token, then for the token's account and its
/// language. Returns the checks and the login and name it saw.
fn ask(host: &Host, client: &Client, anonymous: bool) -> (Vec<Check>, Vec<String>) {
    const CONFIG: &str = "/api/config?fields=version,build";
    let key = &host.key;
    let started = Instant::now();
    let mut status = String::new();
    let instance = get(client, CONFIG).and_then(|r| {
        status.clone_from(&r.status);
        read::<Instance>(client, CONFIG, r)
    });
    // Rounded to the millisecond.
    let elapsed = go_duration(started.elapsed() + Duration::from_micros(500));
    let version = match &instance {
        Ok(i) => version(key, i),
        Err(Fault::Api { .. }) => format!("{}, version not reported ({status})", edition(key)),
        Err(f) => {
            let why = reason(f, client.timeout);
            let unreachable = Check::fail(
                format!("reachable@{key}"),
                format!("cannot reach {}: {why}", host.url),
                "check the URL (`ytrack auth status`), your network, VPN or proxy (HTTPS_PROXY); \
                 raise YTRACK_TIMEOUT on a slow link",
            );
            return (vec![unreachable], vec![]);
        }
    };
    let mut checks = vec![
        Check::pass(
            format!("reachable@{key}"),
            format!("{} answers ({elapsed})", host.url),
        ),
        Check::pass(format!("version@{key}"), version),
    ];
    if anonymous {
        return (checks, vec![]);
    }
    let mut date = None;
    let account = get(client, "/api/users/me?fields=login,fullName").and_then(|r| {
        date = http_date(r.header("Date"));
        whoami(client, &r)
    });
    let now = now_ms();
    let account = match account {
        Ok(account) => account,
        Err(f) => {
            checks.push(refused(key, &f, client.timeout));
            return (checks, vec![]);
        }
    };
    checks.push(Check::pass(format!("auth@{key}"), "the token works"));
    checks.extend(date.map(|date| clock(key, date - now)));
    checks.push(Check::pass(format!("language@{key}"), language(client)));
    let who = [account.login, account.full_name];
    (checks, who.into_iter().flatten().collect())
}

/// The account, with errors that name the path without its query, as in the Go build.
fn whoami(client: &Client, r: &Response) -> Result<Account> {
    const PATH: &str = "/api/users/me";
    client.check(r)?;
    let cut = |e| Fault::Other(format!("decoding {PATH} response: {e}"));
    decode(PATH, r.body().map_err(cut)?, &mut vec![])
}

fn refused(key: &str, f: &Fault, timeout: Duration) -> Check {
    let (summary, fix) = match f {
        Fault::Api { status: 401, .. } => (
            "the token is rejected (HTTP 401)".into(),
            format!("create a new token and run `ytrack auth login --host {key}`"),
        ),
        Fault::Api { status: 403, .. } => (
            "the token is refused (HTTP 403): it may lack the YouTrack scope".into(),
            format!(
                "create a token with the scope YouTrack and run `ytrack auth login --host {key}`"
            ),
        ),
        f => (
            format!("cannot check the token: {}", reason(f, timeout)),
            format!("run `ytrack auth status --host {key} --debug` to see the request"),
        ),
    };
    Check::fail(format!("auth@{key}"), summary, fix)
}

/// Epoch milliseconds of a Date header.
fn http_date(s: &str) -> Option<i64> {
    let at = jiff::fmt::rfc2822::parse(s).ok()?;
    Some(at.timestamp().as_millisecond())
}

/// `skew` is how many milliseconds the host's clock is ahead of this one.
fn clock(key: &str, skew: i64) -> Check {
    let id = format!("clock@{key}");
    if skew.abs() <= MAX_SKEW_MS {
        return Check::pass(id, "clock in sync with the host");
    }
    let side = if skew > 0 { "behind" } else { "ahead of" };
    let by = go_duration(Duration::from_secs((skew.unsigned_abs() + 500) / 1000));
    Check::warn(
        id,
        format!("this computer's clock is {by} {side} the host"),
        "turn on network time sync (Linux: timedatectl set-ntp true; macOS and Windows: set the \
         time automatically in the date settings); work item dates and `today` depend on it",
    )
}

/// The account's UI language, in which YouTrack reads the keywords of commands and searches.
fn language(client: &Client) -> String {
    const PATH: &str = "/api/users/me/profiles/general?fields=locale(locale,language,name)";
    let profile = get(client, PATH).and_then(|r| read::<Profile>(client, PATH, r));
    let locale = profile.ok().and_then(|p| p.locale).unwrap_or_default();
    let code = locale.locale.unwrap_or_default();
    if code.is_empty() {
        return "UI language unknown".into();
    }
    let summary = format!("UI language {} ({code})", locale.name.unwrap_or_default());
    if code.to_lowercase().starts_with("en") {
        return summary;
    }
    summary
        + ": ytrack sends `for:` as `Assignee:`, retries `issue command` with field names, and \
           accepts the names this UI shows"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_clock_difference_it_warns_past_two_minutes_and_says_which_way() {
        assert_eq!(clock("h", 120_000).status, Status::Pass);
        assert_eq!(clock("h", -120_000).status, Status::Pass);
        let c = clock("h", -600_499);
        assert_eq!(c.status, Status::Warn);
        assert_eq!(
            c.summary,
            "this computer's clock is 10m0s ahead of the host"
        );
        let c = clock("h", 120_501);
        assert_eq!(c.summary, "this computer's clock is 2m1s behind the host");
    }

    #[test]
    fn given_a_date_header_it_reads_gmt_and_ignores_other_text() {
        let at = http_date("Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(at, Some(784_111_777_000));
        assert_eq!(http_date(""), None);
        assert_eq!(http_date("soon"), None);
    }

    #[test]
    fn given_a_host_key_only_jetbrains_domains_are_cloud() {
        assert!(is_cloud("Acme.YouTrack.cloud") && is_cloud("acme.myjetbrains.com/youtrack"));
        assert!(!is_cloud("youtrack.cloud.example") && !is_cloud("h/x.youtrack.cloud"));
    }
}
