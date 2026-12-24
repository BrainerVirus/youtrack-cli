//! `ytrack auth`: login, logout, status, switch, token and paths.

use std::io::{IsTerminal, Read};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::Deserialize;

use crate::config::{
    App, Config, Host, HostEntry, MAIN_CHECKOUT, Resolution, Store, StoreFault, env, named_rule,
    shown, validate_path_glob,
};
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::{Parsed, command_path};
use crate::http::Client;
use crate::output::{Style, json_fields, json_str, paint, print, sanitize, write_json};
use crate::prompt::{self, Answer, Cancelled};

/// Runs the subcommand at `path`, e.g. "auth login".
pub fn run(app: &App, path: &str, p: &Parsed) -> Result<()> {
    let edits = matches!(path, "auth paths add" | "auth paths remove");
    match p.args.first() {
        Some(arg) if !edits => {
            return usage(format!(
                "unexpected argument {} for {}",
                quoted(arg),
                quoted(&command_path(path))
            ));
        }
        None if edits => return usage("expected a folder glob, e.g. '~/work/**'"),
        _ => {}
    }
    match path {
        "auth login" => login(app, p),
        "auth logout" => logout(app),
        "auth status" => status(app, p),
        "auth switch" => switch(app),
        "auth token" => token(app),
        "auth paths" => paths(app, p, p.list("add"), p.list("remove")),
        "auth paths add" => paths(app, p, &p.args, &[]),
        "auth paths remove" => paths(app, p, &[], &p.args),
        _ => Err(Fault::Other(format!("unknown command `ytrack {path}`"))),
    }
}

/// The answer to a question, where the end of the input cancels the command.
pub fn answered<T>(answer: Answer<T>) -> Result<T> {
    match answer? {
        Ok(value) => Ok(value),
        Err(Cancelled) => Err(Fault::Cancelled),
    }
}

fn can_prompt(app: &App) -> bool {
    std::io::stdin().is_terminal() && app.io.out_tty
}

pub fn done(app: &App, msg: &str) {
    eprintln!("{} {msg}", paint(app.io.err_color, Style::Green, "✓"));
}

fn nobody<T>() -> Result<T> {
    Err(Fault::Auth(
        "not logged in to any YouTrack host; run `ytrack auth login`".into(),
    ))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct User {
    login: Option<String>,
    full_name: Option<String>,
}

impl User {
    fn fetch(client: &Client) -> Result<User> {
        client.json("GET", "/api/users/me?fields=login,fullName", None)
    }

    fn login(&self) -> &str {
        self.login.as_deref().unwrap_or_default()
    }

    fn full_name(&self) -> &str {
        self.full_name.as_deref().unwrap_or_default()
    }

    /// "jdoe (John Doe)", or only the login when the name adds nothing.
    fn label(&self) -> String {
        match (self.login(), self.full_name()) {
            (login, name) if name.is_empty() || name == login => login.into(),
            (login, name) => format!("{login} ({name})"),
        }
    }
}

const TOKEN_DOCS: &str =
    "https://www.jetbrains.com/help/youtrack/cloud/manage-permanent-token.html";

fn login(app: &App, p: &Parsed) -> Result<()> {
    if p.on("web") {
        return Err(Fault::Other(
            "browser login (--web) is not supported yet; use a permanent token: \
             ytrack auth login --with-token"
                .into(),
        ));
    }
    let mut c = Config::load()?;
    let host = login_host(app, p.on("with-token"))?;
    let key = &host.key;
    // http and https URLs share a key, so a saved token could start to travel unencrypted.
    if let Some(saved) = c.host(key)
        && saved.url.starts_with("https://")
        && !host.is_https()
        && !p.on("allow-insecure-http")
    {
        return usage(format!(
            "{key} is saved as {}; refusing to switch it to plain http \
             (pass --allow-insecure-http to do it anyway)",
            saved.url
        ));
    }
    if !env("YTRACK_TOKEN").is_empty() {
        eprintln!("! YTRACK_TOKEN is set; it overrides the saved token until you unset it.");
    }
    let token = login_token(app, &c, p.on("with-token"), &host)?;

    let user = User::fetch(&app.client_for(&host, token.clone())).map_err(|f| match f {
        Fault::Api {
            status: 401 | 403, ..
        } => Fault::Auth(format!("{key} rejected the token: {}", f.message())),
        f => Fault::Other(format!(
            "could not verify the token with {}: {}",
            host.url,
            f.message()
        )),
    })?;

    let dir = c.dir.display().to_string();
    let stored = Store::new(&c).set(key, &token, p.on("insecure-storage"));
    let storage = stored.map_err(|f| match f {
        StoreFault::File(f) => f,
        StoreFault::NoKeyring(why) => Fault::Other(format!(
            "no usable OS keyring: {why}\n\n\
             The token was verified but not saved. Either:\n  \
             - export YTRACK_TOKEN for this session, or\n  \
             - re-run with --insecure-storage to save it in plain text (mode 0600) under {dir}"
        )),
    })?;
    c.set_host(HostEntry {
        key: key.clone(),
        url: host.url.clone(),
        user: user.login().into(),
        auth: "token".into(),
        storage: storage.into(),
        paths: vec![],
    });
    c.save()?;

    done(app, &format!("Logged in to {key} as {}", user.label()));
    if storage == "file" {
        eprintln!("! Token saved in plain text in {dir}");
    }
    if c.default_host != *key {
        eprintln!("Run `ytrack auth switch --host {key}` to make it the default host.");
    }
    Ok(())
}

fn login_host(app: &App, with_token: bool) -> Result<Host> {
    let mut input = app.host_flag.clone();
    if input.is_empty() {
        input = env("YTRACK_HOST");
    }
    if input.is_empty() {
        if with_token || !can_prompt(app) {
            return usage("--host is required when not running interactively");
        }
        let question = "YouTrack URL (e.g. https://acme.youtrack.cloud):";
        input = answered(prompt::terminal().input(question, ""))?;
    }
    Host::parse(&input)
}

fn login_token(app: &App, c: &Config, with_token: bool, host: &Host) -> Result<String> {
    if with_token {
        let mut text = vec![];
        std::io::stdin()
            .read_to_end(&mut text)
            .map_err(|e| Fault::Other(format!("reading the token from standard input: {e}")))?;
        let token = String::from_utf8_lossy(&text).trim().to_string();
        if token.is_empty() {
            return usage("--with-token: no token on standard input");
        }
        return Ok(token);
    }
    if !can_prompt(app) {
        return usage("--with-token is required when not running interactively");
    }
    const PAGE: &str = "/users/me?tab=account-security";
    let mut page = format!("{}{PAGE}", host.url);
    if page_missing(app.version, app.debug, &host.url, PAGE) {
        // A server with an external Hub keeps the token page there.
        page = TOKEN_DOCS.into();
        eprintln!(
            "\n{} has no token page; it probably uses an external Hub.\n\
             See {TOKEN_DOCS} to create a permanent token in Hub.",
            host.key
        );
    }
    eprintln!(
        "\nCreate a permanent token:\n  \
         1. Open {page}\n  \
         2. Under Tokens, click \"New token...\"\n  \
         3. Name it \"ytrack\" and select the scope \"YouTrack\"\n  \
         4. Create it, copy the token and paste it below\n"
    );
    if let Err(why) = browse(c, &page) {
        eprintln!("Could not open the browser ({why}); open the URL above yourself.");
    }
    let token = answered(prompt::terminal().password("Paste your token:"))?;
    if token.is_empty() {
        return Err(Fault::Other("no token entered".into()));
    }
    Ok(token)
}

/// Whether the server answers 404 for its token page. A failed request counts as present: the
/// browser can still try.
fn page_missing(version: &str, debug: bool, url: &str, page: &str) -> bool {
    let limit = Duration::from_secs(10);
    let agent = format!("ytrack/{version}");
    let c = Client::new(url, String::new(), &agent, limit, debug, String::new());
    let headers = vec![("Accept".into(), "text/html".into())];
    c.send("GET", page, &headers, None)
        .is_ok_and(|r| r.code == 404)
}

/// Splits a launcher command into words as a shell does, with quotes and backslashes.
fn split_words(s: &str) -> Vec<String> {
    let (mut words, mut word, mut quote) = (vec![], None::<String>, None);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None | Some('"'), '\\') => word.get_or_insert_default().extend(chars.next()),
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (_, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

/// Opens a URL with $YTRACK_BROWSER, the browser preference, $BROWSER or the system's opener. The
/// browser's own output is dropped: it would land in the middle of the token prompt.
pub fn browse(c: &Config, url: &str) -> std::result::Result<(), String> {
    let launcher = [
        env("YTRACK_BROWSER"),
        c.browser().to_string(),
        env("BROWSER"),
    ]
    .into_iter()
    .find(|l| !l.is_empty());
    let openers: Vec<Vec<String>> = match launcher {
        Some(l) => vec![split_words(&l)],
        None if cfg!(windows) => vec![split_words("rundll32 url.dll,FileProtocolHandler")],
        None if cfg!(target_os = "macos") => vec![vec!["open".into()]],
        None => ["xdg-open", "x-www-browser", "www-browser", "wslview"]
            .map(|o| vec![o.into()])
            .into(),
    };
    let mut missing = vec![];
    for words in &openers {
        let Some((program, args)) = words.split_first() else {
            continue;
        };
        let ran = Command::new(program)
            .args(args)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match ran {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => {
                return Err(status
                    .code()
                    .map_or_else(|| status.to_string(), |code| format!("exit status {code}")));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && program.contains('/') => {
                let why = crate::config::os_error(&e);
                return Err(format!("exec: {}: stat {program}: {why}", quoted(program)));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing.push(program.as_str()),
            Err(e) => return Err(crate::config::os_error(&e)),
        }
    }
    Err(format!(
        "exec: {}: executable file not found in $PATH",
        quoted(&missing.join(","))
    ))
}

fn logout(app: &App) -> Result<()> {
    let mut c = Config::load()?;
    let (host, _) = app.resolve_host(&c, "")?;
    let key = &host.key;
    let store = Store::new(&c);
    if c.host(key).is_none() && store.get(key)?.0.is_empty() {
        return usage(format!("not logged in to {key}"));
    }
    store.delete(key)?;
    c.remove_host(key);
    c.save()?;
    done(app, &format!("Logged out of {key}"));
    if !env("YTRACK_TOKEN").is_empty() {
        eprintln!("! YTRACK_TOKEN is still set and will keep being used.");
    }
    if !c.default_host.is_empty() && c.default_host != *key {
        eprintln!("Default host is now {}", c.default_host);
    }
    Ok(())
}

fn token(app: &App) -> Result<()> {
    let c = Config::load()?;
    let (host, why) = app.resolve_host(&c, "")?;
    let (token, _) = app.resolve_token(&c, &host, &why)?;
    if token.is_empty() {
        let key = &host.key;
        return Err(Fault::Auth(format!(
            "no token for {key}; run `ytrack auth login --host {key}`"
        )));
    }
    print(format!("{token}\n").as_bytes())
}

/// The key of the logged-in host named by --host, or None without --host.
fn flag_host(app: &App, c: &Config) -> Result<Option<String>> {
    if app.host_flag.is_empty() {
        return Ok(None);
    }
    let key = Host::parse(&app.host_flag)?.key;
    if c.host(&key).is_none() {
        return usage(format!(
            "not logged in to {key}; known hosts: [{}]",
            c.host_keys().join(" ")
        ));
    }
    Ok(Some(key))
}

fn switch(app: &App) -> Result<()> {
    let mut c = Config::load()?;
    let mut keys = c.host_keys();
    if keys.is_empty() {
        return nobody();
    }
    let target = match flag_host(app, &c)? {
        Some(key) => key,
        None if keys.len() == 1 => keys.remove(0),
        None if can_prompt(app) => {
            let current = keys.iter().position(|k| *k == c.default_host);
            let asked = prompt::terminal().select("Default host:", &keys, current.unwrap_or(0));
            keys.remove(answered(asked)?)
        }
        None => return usage("--host is required when not running interactively"),
    };
    c.default_host.clone_from(&target);
    c.save()?;
    done(app, &format!("Default host is now {target}"));
    Ok(())
}

/// Writes one JSON object with `names` as its keys, each value from `value`.
fn json_object(out: &mut Vec<u8>, names: &[String], value: impl Fn(&str, &mut Vec<u8>)) {
    out.push(b'{');
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        json_str(out, name);
        out.push(b':');
        value(name, out);
    }
    out.push(b'}');
}

/// Writes `items` as a JSON array.
fn json_array<T>(out: &mut Vec<u8>, items: &[T], each: impl Fn(&T, &mut Vec<u8>)) {
    out.push(b'[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        each(item, out);
    }
    out.push(b']');
}

fn paths(app: &App, p: &Parsed, add: &[String], remove: &[String]) -> Result<()> {
    let json = json_fields(p)?;
    let mut c = Config::load()?;
    let named = flag_host(app, &c)?;
    if add.is_empty() && remove.is_empty() {
        let keys = named.map_or_else(|| c.host_keys(), |key| vec![key]);
        if keys.is_empty() {
            return nobody();
        }
        return show_paths(app, p, json.as_deref(), &c, &keys);
    }
    let mut keys = c.host_keys();
    let key = match named {
        Some(key) => key,
        None if keys.is_empty() => return nobody(),
        None if keys.len() == 1 => keys.remove(0),
        None => {
            return usage(format!(
                "--host is required to change paths when more than one host is logged in; \
                 known hosts: [{}]",
                keys.join(" ")
            ));
        }
    };
    let own = |globs: &[String]| globs.iter().map(|g| named_rule(g)).collect::<Vec<_>>();
    let (add, remove) = (&own(add), &own(remove));
    for glob in add {
        validate_path_glob(glob).or_else(usage)?;
    }
    for glob in remove {
        if !c.remove_path(&key, glob) {
            eprintln!("! {} was not a path of {key}", sanitize(&shown(glob), true));
        }
    }
    for glob in add {
        let name = sanitize(&shown(glob), true);
        match c.find_path(&key, glob) {
            Some(stored) if stored == glob => eprintln!("! {name} is already a path of {key}"),
            Some(stored) => eprintln!(
                "! {name} is already a path of {key}, as {} (case does not matter on this OS)",
                sanitize(&shown(stored), true)
            ),
            None => c.add_path(&key, glob),
        }
    }
    c.save()?;
    if json.is_some() {
        return show_paths(app, p, json.as_deref(), &c, &[key]);
    }
    let left = c.host(&key).map_or(&[][..], |h| &h.paths);
    let left = if left.is_empty() {
        "(none)".into()
    } else {
        sanitize(&shown(&left.join(", ")), true)
    };
    done(app, &format!("Paths of {key}: {left}"));
    Ok(())
}

fn show_paths(
    app: &App,
    p: &Parsed,
    json: Option<&[String]>,
    c: &Config,
    keys: &[String],
) -> Result<()> {
    let of = |key: &String| c.host(key).map_or(&[][..], |h| &h.paths);
    if let Some(names) = json {
        let mut out = vec![];
        json_array(&mut out, keys, |key, out| {
            json_object(out, names, |name, out| match name {
                "host" => json_str(out, key),
                _ => json_array(out, of(key), |glob, out| json_str(out, &shown(glob))),
            });
        });
        out.push(b'\n');
        return write_json(&app.io, p, &out);
    }
    let mut text = String::new();
    for key in keys {
        text += &format!("{}\n", sanitize(key, true));
        if of(key).is_empty() {
            text += "  (no paths)\n";
        }
        for glob in of(key) {
            text += &format!("  {}\n", sanitize(&shown(glob), true));
        }
    }
    print(text.as_bytes())
}

/// Hides a token, keeping only the prefix that tells a permanent one from something else.
fn mask(token: &str) -> String {
    let prefix = ["perm:", "perm-"]
        .into_iter()
        .find(|p| token.starts_with(p));
    format!("{}****", prefix.unwrap_or_default())
}

struct Status {
    host: Host,
    active: bool,
    /// Why the active host is; empty for the others.
    why: Resolution,
    paths: Vec<String>,
    storage: String,
    user: User,
    /// Masked.
    token: String,
    source: &'static str,
    /// "ok", "rejected", "no_token" or "error".
    state: &'static str,
    error: String,
}

impl Status {
    fn check(app: &App, c: &Config, host: Host, active: Option<Resolution>) -> Result<Status> {
        let (token, source) = match &active {
            Some(why) => app.resolve_token(c, &host, why)?,
            None => Store::new(c).get(&host.key)?,
        };
        let entry = c.host(&host.key).cloned().unwrap_or_default();
        let mut s = Status {
            active: active.is_some(),
            why: active.unwrap_or_default(),
            paths: entry.paths,
            storage: entry.storage,
            user: User::default(),
            token: String::new(),
            source,
            state: "no_token",
            error: "no token stored".into(),
            host,
        };
        if token.is_empty() {
            return Ok(s);
        }
        s.token = mask(&token);
        (s.state, s.error) = match User::fetch(&app.client_for(&s.host, token)) {
            Ok(user) => {
                s.user = user;
                ("ok", String::new())
            }
            Err(f @ Fault::Api { status: 403, .. }) => (
                "rejected",
                format!("{}; the token may lack the YouTrack scope", f.message()),
            ),
            Err(f @ Fault::Api { status: 401, .. }) => ("rejected", f.message().into()),
            Err(f) => ("error", f.message().into()),
        };
        Ok(s)
    }

    fn export(&self, name: &str, out: &mut Vec<u8>) {
        let text = match name {
            "active" => return out.extend(self.active.to_string().as_bytes()),
            "paths" => {
                return json_array(out, &self.paths, |glob, out| json_str(out, &shown(glob)));
            }
            "host" => &self.host.key,
            "url" => &self.host.url,
            "resolvedBy" => self.why.source,
            "matchedPath" => &self.why.glob,
            "login" => self.user.login(),
            "fullName" => self.user.full_name(),
            "token" => &self.token,
            "tokenSource" => self.source,
            "storage" => &self.storage,
            "state" => self.state,
            _ => &self.error,
        };
        json_str(out, text);
    }

    fn render(&self, color: bool) -> String {
        let glob = sanitize(&self.why.glob, true);
        let why = match self.why.source {
            "flag" => " (--host)".into(),
            "env" => " (YTRACK_HOST)".into(),
            "path" => format!(" (current folder matches {glob})"),
            MAIN_CHECKOUT => format!(" (this worktree's main checkout matches {glob})"),
            "default" => " (default host)".into(),
            _ => String::new(),
        };
        let mut out = paint(color, Style::Bold, &self.host.key) + "\n";
        out += &if self.state == "ok" {
            let ok = paint(color, Style::Green, "✓");
            format!("  {ok} Logged in as {}\n", self.user.label())
        } else {
            let failed = paint(color, Style::Red, "X");
            format!("  {failed} Not authenticated: {}\n", self.error)
        };
        out += &format!("  - Active host: {}{why}\n", self.active);
        out += &format!("  - URL: {}\n", self.host.url);
        if !self.paths.is_empty() {
            let paths = sanitize(&shown(&self.paths.join(", ")), true);
            out += &format!("  - Paths: {paths}\n");
        }
        if !self.token.is_empty() {
            out += &format!("  - Token: {} (from {})\n", self.token, self.source);
        }
        out
    }
}

fn status(app: &App, p: &Parsed) -> Result<()> {
    let json = json_fields(p)?;
    let c = Config::load()?;
    let active = app.resolve_host(&c, "");
    let targets: Vec<Host> = if app.host_flag.is_empty() {
        let mut all: Vec<Host> = c
            .hosts
            .iter()
            .map(|h| {
                Host::parse(&h.url).unwrap_or_else(|_| Host {
                    url: h.url.clone(),
                    key: h.key.clone(),
                })
            })
            .collect();
        // $YTRACK_HOST with $YTRACK_TOKEN is a login too.
        if let Ok((host, _)) = &active
            && !env("YTRACK_TOKEN").is_empty()
            && all.iter().all(|h| h.key != host.key)
        {
            all.push(host.clone());
        }
        all
    } else {
        // An unusable --host fails here; it is the only host asked about.
        vec![app.resolve_host(&c, "")?.0]
    };
    if targets.is_empty() {
        return nobody();
    }
    let mut statuses = vec![];
    for host in targets {
        let why = match &active {
            Ok((h, why)) if h.key == host.key => Some(why.clone()),
            _ => None,
        };
        statuses.push(Status::check(app, &c, host, why)?);
    }
    if let Some(names) = json {
        let mut out = vec![];
        json_array(&mut out, &statuses, |s, out| {
            json_object(out, &names, |name, out| s.export(name, out));
        });
        out.push(b'\n');
        write_json(&app.io, p, &out)?;
    } else {
        let blocks: Vec<String> = statuses.iter().map(|s| s.render(app.io.color)).collect();
        print(blocks.join("\n").as_bytes())?;
    }
    // The report already says what is wrong, so only the exit code is left.
    match () {
        () if statuses
            .iter()
            .any(|s| matches!(s.state, "rejected" | "no_token")) =>
        {
            Err(Fault::Silent(4))
        }
        () if statuses.iter().any(|s| s.state != "ok") => Err(Fault::Silent(1)),
        () => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_token_its_mask_keeps_only_the_prefix() {
        assert_eq!(mask("perm-am9obg==.s3cret"), "perm-****");
        assert_eq!(mask("perm:am9obg==.s3cret"), "perm:****");
        assert_eq!(mask("s3cret"), "****");
    }

    #[test]
    fn given_an_https_server_that_hangs_up_the_token_page_counts_as_present() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || drop(listener.accept()));
        assert!(!page_missing(
            "test",
            false,
            &format!("https://{at}"),
            "/users/me"
        ));
    }

    #[test]
    fn given_a_launcher_it_is_split_as_a_shell_does() {
        assert_eq!(split_words("firefox -P x"), ["firefox", "-P", "x"]);
        assert_eq!(
            split_words(r#""/opt/My Browser/run" --a='b c' d\ e """#),
            ["/opt/My Browser/run", "--a=b c", "d e", ""]
        );
    }
}
