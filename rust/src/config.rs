//! hosts.yml, config.yml and credentials.yml, and which host and token a command uses.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use saphyr::{LoadableYamlNode, Yaml};

use crate::fault::{Fault, Result, quoted, usage};
use crate::http::Client;
use crate::keyring;
use crate::output::Io;

pub fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

fn config_dir() -> Result<PathBuf> {
    let (own, xdg, home) = (
        env("YTRACK_CONFIG_DIR"),
        env("XDG_CONFIG_HOME"),
        env("HOME"),
    );
    match (own.as_str(), xdg.as_str(), home.as_str()) {
        ("", "", "") => Err(Fault::Other(
            "cannot locate the config directory: $HOME is not defined".into(),
        )),
        ("", "", home) => Ok(Path::new(home).join(".config/ytrack")),
        ("", xdg, _) => Ok(Path::new(xdg).join("ytrack")),
        (own, _, _) => Ok(own.into()),
    }
}

/// Reads a YAML file; a missing one is empty.
fn read_yaml<T: Default>(path: &Path, read: impl FnOnce(&Yaml) -> T) -> Result<T> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(Fault::Other(format!("open {}: {e}", path.display()))),
    };
    let docs = Yaml::load_from_str(&text)
        .map_err(|_| Fault::Other(format!("invalid {}: not valid YAML", path.display())))?;
    Ok(docs.first().map_or_else(T::default, read))
}

fn text(y: &Yaml, key: &str) -> String {
    y.as_mapping_get(key)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

pub struct HostEntry {
    pub key: String,
    pub url: String,
    pub paths: Vec<String>,
}

pub struct Config {
    dir: PathBuf,
    default_host: String,
    pub hosts: Vec<HostEntry>,
}

impl Config {
    pub fn load() -> Result<Config> {
        let dir = config_dir()?;
        // Read for its errors, as the Go CLI does.
        read_yaml(&dir.join("config.yml"), |_| ())?;
        let (default_host, mut hosts) = read_yaml(&dir.join("hosts.yml"), |y| {
            let mut hosts = vec![];
            for (key, v) in y
                .as_mapping_get("hosts")
                .and_then(|h| h.as_mapping())
                .into_iter()
                .flatten()
            {
                let paths = v
                    .as_mapping_get("paths")
                    .and_then(|p| p.as_sequence())
                    .into_iter()
                    .flatten();
                hosts.push(HostEntry {
                    key: key.as_str().unwrap_or_default().to_string(),
                    url: text(v, "url"),
                    paths: paths.filter_map(|p| p.as_str()).map(String::from).collect(),
                });
            }
            (text(y, "default_host"), hosts)
        })?;
        hosts.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(Config {
            dir,
            default_host,
            hosts,
        })
    }

    fn host(&self, key: &str) -> Option<&HostEntry> {
        self.hosts.iter().find(|h| h.key == key)
    }
}

pub struct Host {
    pub url: String,
    pub key: String,
}

impl Host {
    /// Normalizes "acme.youtrack.cloud", "https://acme.youtrack.cloud/" or a pasted REST root.
    pub fn parse(input: &str) -> Result<Host> {
        let s = input.trim();
        if s.is_empty() {
            return usage("host is empty");
        }
        let q = quoted(input);
        let (scheme, rest) = s.split_once("://").unwrap_or(("https", s));
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "https" && scheme != "http" {
            return usage(format!("invalid host {q}: scheme must be http or https"));
        }
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if authority.is_empty() {
            return usage(format!("invalid host {q}: missing hostname"));
        }
        if authority.contains('@') {
            return usage(format!(
                "invalid host {q}: credentials in the URL are not allowed"
            ));
        }
        let path = path.trim_end_matches('/');
        let path = path
            .strip_suffix("/api")
            .unwrap_or(path)
            .trim_end_matches('/');
        let (name, port) = match authority.rsplit_once(':') {
            Some((n, p)) if !authority.ends_with(']') => (n, p),
            _ => (authority, ""),
        };
        let mut key = if name.starts_with('[') {
            name.to_ascii_lowercase()
        } else {
            idna::domain_to_ascii(name)
                .or_else(|_| usage(format!("invalid host {q}: invalid hostname")))?
        };
        if !port.is_empty() && port != if scheme == "https" { "443" } else { "80" } {
            key = format!("{key}:{port}");
        }
        key.push_str(path);
        Ok(Host {
            url: format!("{scheme}://{key}"),
            key,
        })
    }

    fn is_loopback(&self) -> bool {
        let authority = self.key.split('/').next().unwrap_or_default();
        let name = authority
            .rsplit_once(':')
            .filter(|_| !authority.ends_with(']'))
            .map_or(authority, |(n, _)| n);
        name == "localhost"
            || name.ends_with(".localhost")
            || name.starts_with("127.")
            || name == "[::1]"
    }
}

/// Matches a hosts.yml path glob: * stays within a folder, **/ is any number of folders and a
/// trailing /** also matches the folder itself.
fn glob_match(glob: &str, path: &str) -> bool {
    if glob == "/**" {
        return path.is_empty() || path.starts_with('/');
    }
    if let Some(rest) = glob.strip_prefix("**/") {
        let mut at = path;
        loop {
            if glob_match(rest, at) {
                return true;
            }
            match at.split_once('/') {
                Some((folder, next)) if !folder.is_empty() => at = next,
                _ => return false,
            }
        }
    }
    if let Some(rest) = glob.strip_prefix('*') {
        let (deep, rest) = rest.strip_prefix('*').map_or((false, rest), |r| (true, r));
        let end = if deep {
            path.len()
        } else {
            path.find('/').unwrap_or(path.len())
        };
        return (0..=end)
            .filter(|&i| path.is_char_boundary(i))
            .any(|i| glob_match(rest, &path[i..]));
    }
    match (glob.chars().next(), path.chars().next()) {
        (None, None) => true,
        (Some(a), Some(b)) if a == b => glob_match(&glob[a.len_utf8()..], &path[b.len_utf8()..]),
        _ => false,
    }
}

/// A Go duration such as 30s, 1m30s or 1.5h.
fn parse_go_duration(s: &str) -> Option<Duration> {
    let number = |c: char| c.is_ascii_digit() || c == '.';
    let mut rest = s;
    let mut ms = 0.0;
    while !rest.is_empty() {
        let (n, tail) = rest.split_at(rest.find(|c| !number(c))?);
        let (unit, tail) = tail.split_at(tail.find(number).unwrap_or(tail.len()));
        ms += n.parse::<f64>().ok()?
            * match unit {
                "h" => 3_600_000.0,
                "m" => 60_000.0,
                "s" => 1000.0,
                "ms" => 1.0,
                "us" => 1e-3,
                "ns" => 1e-6,
                _ => return None,
            };
        rest = tail;
    }
    (ms > 0.0).then(|| Duration::from_millis((ms as u64).max(1)))
}

/// What a run knows before its command starts.
pub struct App {
    pub io: Io,
    pub version: &'static str,
    pub host_flag: String,
    pub debug: bool,
}

impl App {
    /// --host, $YTRACK_HOST, a folder rule, then the default host; and why.
    fn pick_host(&self, c: &Config) -> Result<(Host, String, bool)> {
        let from_env = env("YTRACK_HOST");
        let (input, why, explicit) = if !self.host_flag.is_empty() {
            (self.host_flag.clone(), "by --host".into(), true)
        } else if !from_env.is_empty() {
            (from_env, "by YTRACK_HOST".into(), true)
        } else if let Some((key, glob)) = folder_rule(c) {
            (key, format!("by the folder rule {glob}"), false)
        } else {
            (c.default_host.clone(), "as the default host".into(), false)
        };
        if input.is_empty() {
            return Err(Fault::Auth(
                "no YouTrack host configured; run `ytrack auth login` or set YTRACK_HOST".into(),
            ));
        }
        let host = Host::parse(&input)?;
        match c.host(&host.key) {
            Some(e) if !e.url.is_empty() => Ok((Host::parse(&e.url)?, why, explicit)),
            _ => Ok((host, why, explicit)),
        }
    }

    fn token(&self, c: &Config, host: &Host, explicit: bool) -> Result<String> {
        let given = env("YTRACK_TOKEN");
        if !given.is_empty() {
            if c.host(&host.key).is_none() && !explicit {
                eprintln!(
                    "! sending YTRACK_TOKEN to {}, which is not a logged-in host in hosts.yml",
                    host.key
                );
            }
            return Ok(given);
        }
        if let Some(token) = keyring::get(&host.key)? {
            return Ok(token);
        }
        read_yaml(&c.dir.join("credentials.yml"), |y| text(y, &host.key))
    }

    /// A client for the host and token this run resolves to; exit 4 when either is missing.
    pub fn client(&self) -> Result<(Client, Host)> {
        let c = Config::load()?;
        let (host, why, explicit) = self.pick_host(&c)?;
        let key = &host.key;
        let token = self.token(&c, &host, explicit)?;
        if token.is_empty() {
            return Err(Fault::Auth(format!(
                "not logged in to {key}; run `ytrack auth login --host {key}` or set YTRACK_TOKEN"
            )));
        }
        if host.url.starts_with("http://") && !host.is_loopback() {
            eprintln!(
                "! {} uses plain http; requests and tokens are sent unencrypted",
                host.url
            );
        }
        let mut timeout = Duration::from_secs(60);
        let asked = env("YTRACK_TIMEOUT");
        if !asked.is_empty() {
            match parse_go_duration(&asked) {
                Some(d) => timeout = d,
                None => eprintln!(
                    "! ignoring YTRACK_TIMEOUT={}: want a positive duration such as 30s or 2m; using 1m0s",
                    quoted(&asked)
                ),
            }
        }
        let several = c.hosts.iter().any(|h| h.key != *key);
        let from = if several {
            format!(" from {key} (chosen {why})")
        } else {
            String::new()
        };
        let debug = self.debug
            || !matches!(
                env("YTRACK_DEBUG").to_ascii_lowercase().as_str(),
                "" | "0" | "f" | "false"
            );
        Ok((
            Client::new(
                &host.url,
                token,
                &format!("ytrack/{}", self.version),
                timeout,
                debug,
                from,
            ),
            host,
        ))
    }
}

/// The host whose path glob matches the working directory with the longest literal prefix.
fn folder_rule(c: &Config) -> Option<(String, String)> {
    let cwd = std::env::current_dir().ok()?;
    let cwd = cwd.to_str()?;
    let mut best: Option<(usize, String, String)> = None;
    for h in &c.hosts {
        for raw in &h.paths {
            let glob = raw
                .strip_prefix('~')
                .map_or(raw.clone(), |rest| env("HOME") + rest);
            let literal = glob.find('*').unwrap_or(glob.len());
            if best.as_ref().is_none_or(|b| literal > b.0)
                && glob_match(glob.trim_end_matches('/'), cwd)
            {
                best = Some((literal, h.key.clone(), raw.clone()));
            }
        }
    }
    best.map(|(_, key, glob)| (key, glob))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_path_glob_it_follows_the_folder_rules() {
        assert!(
            glob_match("/w/**", "/w")
                && glob_match("/w/**", "/w/a/b")
                && !glob_match("/w/**", "/work")
        );
        assert!(glob_match("/w/*/src", "/w/app/src") && !glob_match("/w/*/src", "/w/a/b/src"));
        assert!(glob_match("/w/**/src", "/w/a/b/src") && glob_match("/w/**/src", "/w/src"));
    }

    #[test]
    fn given_go_durations_it_reads_them_and_refuses_the_rest() {
        assert_eq!(parse_go_duration("1m30s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_go_duration("1.5s"), Some(Duration::from_millis(1500)));
        assert_eq!(
            [
                parse_go_duration("30"),
                parse_go_duration(""),
                parse_go_duration("-5s")
            ],
            [None; 3]
        );
    }
}
