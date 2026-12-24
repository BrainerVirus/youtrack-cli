//! ytrack's releases on GitHub: the REST API, or the releases page once the API's rate limit is
//! spent.

use std::cell::OnceCell;
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use super::process;
use super::stamp::Stamp;
use super::version::is_tag;
use super::web::{Http, Request, WebError, host, is_https, join};
use crate::config::env;
use crate::fault::quoted;
use crate::http::escape;

pub const REPO: &str = "BrainerVirus/youtrack-cli";
pub const API: &str = "https://api.github.com";
const WEB: &str = "https://github.com";
pub const GITHUB_JSON: &str = "application/vnd.github+json";
const MAX_JSON: u64 = 1 << 20;

#[derive(Default)]
pub struct Release {
    pub tag: String,
    pub url: String,
    pub prerelease: bool,
    pub draft: bool,
    pub published_at: Stamp,
    assets: Vec<Asset>,
    /// Read from the releases page: it lists no assets and no publication time, so any name is an
    /// asset at its download URL.
    pub from_web: bool,
}

#[derive(Clone, Default)]
pub struct Asset {
    pub name: String,
    pub url: String,
    /// Serves the same bytes through the REST API.
    pub api_url: String,
}

/// GitHub's JSON. Go reads null as an empty value.
#[derive(Deserialize)]
struct ReleaseJson {
    tag_name: Option<String>,
    html_url: Option<String>,
    prerelease: Option<bool>,
    draft: Option<bool>,
    published_at: Option<String>,
    assets: Option<Vec<AssetJson>>,
}

#[derive(Deserialize)]
struct AssetJson {
    name: Option<String>,
    browser_download_url: Option<String>,
    url: Option<String>,
}

pub fn parse_release(body: &[u8]) -> Result<Release, String> {
    // As Go's decoder, this reads one value and ignores what follows it.
    let mut json = serde_json::Deserializer::from_slice(body);
    let r = ReleaseJson::deserialize(&mut json).map_err(|e| e.to_string())?;
    let published_at = match r.published_at {
        None => Stamp::default(),
        Some(s) => Stamp::parse(&s).ok_or_else(|| format!("invalid time {}", quoted(&s)))?,
    };
    let assets = r.assets.unwrap_or_default().into_iter().map(|a| Asset {
        name: a.name.unwrap_or_default(),
        url: a.browser_download_url.unwrap_or_default(),
        api_url: a.url.unwrap_or_default(),
    });
    Ok(Release {
        tag: r.tag_name.unwrap_or_default(),
        url: r.html_url.unwrap_or_default(),
        prerelease: r.prerelease.unwrap_or_default(),
        draft: r.draft.unwrap_or_default(),
        published_at,
        assets: assets.collect(),
        from_web: false,
    })
}

impl Release {
    /// The release the releases page names.
    pub fn named(tag: &str) -> Release {
        Release {
            tag: tag.into(),
            url: format!("{WEB}/{REPO}/releases/tag/{}", escape(tag)),
            from_web: true,
            ..Release::default()
        }
    }

    pub fn version(&self) -> &str {
        self.tag.strip_prefix('v').unwrap_or(&self.tag)
    }

    pub fn stable(&self) -> bool {
        !self.draft && !self.prerelease
    }

    pub fn asset(&self, name: &str) -> Option<Asset> {
        if self.from_web {
            return Some(Asset {
                name: name.into(),
                url: format!(
                    "{WEB}/{REPO}/releases/download/{}/{}",
                    escape(&self.tag),
                    escape(name)
                ),
                api_url: String::new(),
            });
        }
        self.assets.iter().find(|a| a.name == name).cloned()
    }
}

#[derive(Debug, PartialEq)]
pub enum ReleaseError {
    NotFound,
    Failed(String),
}

impl ReleaseError {
    pub fn message(self) -> String {
        match self {
            ReleaseError::NotFound => "release not found".into(),
            ReleaseError::Failed(m) => m,
        }
    }
}

enum ApiError {
    /// The rate limit is spent, until then if GitHub said when.
    Limited(Option<Stamp>),
    Other(ReleaseError),
}

/// Where the GitHub token comes from. It raises the API's limit from 60 requests an hour per
/// address to 5,000 per account.
pub enum Token {
    /// $GH_TOKEN or $GITHUB_TOKEN. A command's own release check never starts a process.
    Env,
    /// Those, else the gh CLI's login, asked once.
    EnvOrGh(OnceCell<String>),
}

impl Token {
    pub fn get(&self) -> String {
        for name in ["GH_TOKEN", "GITHUB_TOKEN"] {
            let token = env(name);
            if !token.trim().is_empty() {
                return token.trim().into();
            }
        }
        match self {
            Token::Env => String::new(),
            Token::EnvOrGh(cell) => cell.get_or_init(gh_token).clone(),
        }
    }
}

/// The gh CLI's github.com token, or "" when gh is missing, logged out or slower than a second.
fn gh_token() -> String {
    let mut gh = Command::new("gh");
    gh.args(["auth", "token", "--hostname", "github.com"]);
    let ran = process::run(gh, Duration::from_secs(1), false);
    let token = String::from_utf8_lossy(&ran.output).trim().to_string();
    if ran.error.is_some() || token.contains([' ', '\t', '\r', '\n']) {
        return String::new();
    }
    token
}

pub struct GitHub {
    pub web: Box<dyn Http>,
    pub token: Token,
}

impl GitHub {
    /// The token for a request to `url`: only https to the API's host gets it.
    pub fn token_for(&self, url: &str) -> String {
        if is_https(url) && host(url) == host(API) {
            self.token.get()
        } else {
            String::new()
        }
    }

    /// The newest release that is neither a draft nor a prerelease.
    pub fn latest(&self) -> Result<Release, ReleaseError> {
        match self.api("releases/latest") {
            Ok(rel) => Ok(rel),
            Err(ApiError::Other(e)) => Err(e),
            Err(ApiError::Limited(reset)) => fallback(reset, self.latest_tag()),
        }
    }

    /// The release for `tag`, with or without its "v".
    pub fn tag(&self, tag: &str) -> Result<Release, ReleaseError> {
        let tag = if tag.starts_with('v') {
            tag.to_string()
        } else {
            format!("v{tag}")
        };
        match self.api(&format!("releases/tags/{}", escape(&tag))) {
            // Go installs whatever release the answer describes.
            Ok(rel) if rel.tag != tag => Err(ReleaseError::Failed(format!(
                "refusing to upgrade: asked for release {tag}, but GitHub answered with {}",
                quoted(&rel.tag)
            ))),
            Ok(rel) => Ok(rel),
            Err(ApiError::Other(e)) => Err(e),
            Err(ApiError::Limited(reset)) => {
                fallback(reset, self.tag_exists(&tag).map(|()| tag.clone()))
            }
        }
    }

    fn api(&self, path: &str) -> Result<Release, ApiError> {
        let failed = |why: String| {
            ApiError::Other(ReleaseError::Failed(format!("checking releases: {why}")))
        };
        let url = format!("{API}/repos/{REPO}/{path}");
        let token = self.token_for(&url);
        let request = Request {
            accept: GITHUB_JSON,
            token: &token,
            ..Request::get(&url)
        };
        let mut answer = self.web.send(&request).map_err(|e| match e {
            WebError::OffHttps => failed("the API redirected off https: redirect off https".into()),
            WebError::Failed(why) => failed(why),
        })?;
        match answer.status {
            200 => {}
            404 => return Err(ApiError::Other(ReleaseError::NotFound)),
            status => {
                if matches!(status, 403 | 429) {
                    let body = answer.read(4 << 10).unwrap_or_default();
                    let limited = rate_limit(
                        |name| answer.header(name).to_string(),
                        &String::from_utf8_lossy(&body),
                        Stamp::now(),
                    );
                    if let Some(reset) = limited {
                        return Err(ApiError::Limited(reset));
                    }
                }
                return Err(failed(format!("GitHub answered HTTP {status}")));
            }
        }
        let rel = answer
            .read(MAX_JSON)
            .and_then(|body| parse_release(&body))
            .map_err(failed)?;
        if rel.tag.is_empty() {
            return Err(failed("the answer has no tag".into()));
        }
        Ok(rel)
    }

    /// The tag that github.com's "latest release" page redirects to. The redirect is not followed.
    fn latest_tag(&self) -> Result<String, ReleaseError> {
        let url = format!("{WEB}/{REPO}/releases/latest");
        let request = Request {
            follow: false,
            ..Request::get(&url)
        };
        let answer = self.web.send(&request).map_err(web_failure)?;
        match answer.status {
            404 => Err(ReleaseError::NotFound),
            300..=399 => redirected_tag(&url, answer.header("Location")),
            status => Err(ReleaseError::Failed(format!(
                "{url}: HTTP {status}, not a redirect"
            ))),
        }
    }

    fn tag_exists(&self, tag: &str) -> Result<(), ReleaseError> {
        let url = format!("{WEB}/{REPO}/releases/tag/{}", escape(tag));
        let request = Request {
            method: "HEAD",
            ..Request::get(&url)
        };
        match self.web.send(&request).map_err(web_failure)?.status {
            200 => Ok(()),
            404 => Err(ReleaseError::NotFound),
            status => Err(ReleaseError::Failed(format!("{url}: HTTP {status}"))),
        }
    }
}

fn web_failure(e: WebError) -> ReleaseError {
    ReleaseError::Failed(match e {
        WebError::OffHttps => "redirect off https".into(),
        WebError::Failed(why) => why,
    })
}

/// The release the page named after the API refused, or why there is none.
fn fallback(
    reset: Option<Stamp>,
    tag: Result<String, ReleaseError>,
) -> Result<Release, ReleaseError> {
    match tag {
        Ok(tag) => Ok(Release::named(&tag)),
        Err(ReleaseError::NotFound) => Err(ReleaseError::NotFound),
        Err(ReleaseError::Failed(why)) => {
            let until = reset.map_or(String::new(), |t| {
                format!(" until {}", t.local().hour_minute())
            });
            Err(ReleaseError::Failed(format!(
                "checking releases: GitHub's API is rate-limited{until}; set GH_TOKEN (or log in \
                 with gh) and retry (the releases page failed too: {why})"
            )))
        }
    }
}

/// Whether a 403 or 429 is a spent rate limit, and when it ends.
fn rate_limit(header: impl Fn(&str) -> String, body: &str, now: Stamp) -> Option<Option<Stamp>> {
    let spent = header("X-RateLimit-Remaining") == "0";
    let retry = header("Retry-After");
    if !spent && retry.is_empty() && !body.to_lowercase().contains("rate limit") {
        return None;
    }
    if let Ok(secs) = retry.parse::<u32>() {
        return Some(Some(now.plus(Duration::from_secs(secs.into()))));
    }
    let reset = header("X-RateLimit-Reset").parse().ok();
    Some(reset.filter(|_| spent).map(Stamp::unix))
}

/// The release tag in the page's redirect. One off https, to another host or repository, or to
/// something that is not a release tag is refused.
fn redirected_tag(url: &str, location: &str) -> Result<String, ReleaseError> {
    let failed = |why: String| Err(ReleaseError::Failed(format!("{url}{why}")));
    if location.is_empty() {
        return failed(": http: no Location header in response".into());
    }
    let to = join(url, location);
    if !is_https(&to) || host(&to) != host(url) {
        return failed(format!(" redirected off {}", host(url)));
    }
    let path = to["https://".len() + host(&to).len()..]
        .split('?')
        .next()
        .unwrap_or_default();
    let releases = format!("/{REPO}/releases");
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    if same(path.strip_suffix('/').unwrap_or(path), &releases) {
        return Err(ReleaseError::NotFound);
    }
    let prefix = format!("{releases}/tag/");
    match path.split_at_checked(prefix.len()) {
        Some((start, tag)) if same(start, &prefix) => {
            if is_tag(tag) {
                Ok(tag.into())
            } else {
                failed(format!(" redirected to {}, not a release tag", quoted(tag)))
            }
        }
        _ => failed(" redirected to another repository".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upgrade::web::Web;

    const LATEST: &str = "https://github.com/BrainerVirus/youtrack-cli/releases/latest";

    #[test]
    fn given_the_latest_page_only_a_tag_of_this_repository_is_read() {
        let tag = |location| redirected_tag(LATEST, location);
        let base = "https://github.com/BrainerVirus/youtrack-cli/releases";
        assert_eq!(
            tag("https://github.com/BrainerVirus/youtrack-cli/releases/tag/v0.11.0"),
            Ok("v0.11.0".into())
        );
        assert_eq!(
            tag("/brainervirus/YouTrack-CLI/releases/tag/v0.11.0"),
            Ok("v0.11.0".into())
        );
        assert_eq!(tag(base), Err(ReleaseError::NotFound));
        for location in [
            "",
            "http://github.com/BrainerVirus/youtrack-cli/releases/tag/v0.11.0",
            "https://evil.example/BrainerVirus/youtrack-cli/releases/tag/v0.11.0",
            "https://github.com/evil/youtrack-cli/releases/tag/v0.11.0",
            "https://github.com/BrainerVirus/youtrack-cli/releases/tag/nightly",
            "https://github.com/BrainerVirus/youtrack-cli/releases/tag/v1.0.0/../../x",
        ] {
            assert!(
                matches!(tag(location), Err(ReleaseError::Failed(_))),
                "{location}"
            );
        }
    }

    #[test]
    fn given_a_403_it_tells_a_rate_limit_from_a_refusal() {
        let now = Stamp::unix(1_000);
        let limit = |headers: &[(&str, &str)], body| {
            let get = |name: &str| {
                let found = headers.iter().find(|h| h.0 == name);
                found.map_or(String::new(), |h| h.1.to_string())
            };
            rate_limit(get, body, now)
        };
        assert_eq!(limit(&[("X-RateLimit-Remaining", "12")], "Forbidden"), None);
        assert_eq!(
            limit(
                &[
                    ("X-RateLimit-Remaining", "0"),
                    ("X-RateLimit-Reset", "2000")
                ],
                ""
            ),
            Some(Some(Stamp::unix(2_000)))
        );
        assert_eq!(
            limit(&[("Retry-After", "60")], ""),
            Some(Some(Stamp::unix(1_060)))
        );
        assert_eq!(limit(&[], "a Secondary Rate Limit"), Some(None));
        // The hourly limit is not spent, so its reset says nothing about this one.
        let left = [
            ("X-RateLimit-Remaining", "12"),
            ("X-RateLimit-Reset", "2000"),
        ];
        assert_eq!(limit(&left, "a secondary rate limit"), Some(None));
    }

    #[test]
    fn given_the_token_only_the_api_over_https_gets_it() {
        let gh = GitHub {
            web: Box::new(Web::new("1.0.0", Duration::from_secs(1), None)),
            token: Token::EnvOrGh(OnceCell::from("secret".to_string())),
        };
        if !Token::Env.get().is_empty() {
            return; // The environment's token wins over the one above.
        }
        assert_eq!(gh.token_for("https://api.github.com/repos/x"), "secret");
        for url in [
            "http://api.github.com/x",
            "https://github.com/x",
            "https://api.github.com.evil.example/x",
            "https://api.github.com:8443/x",
        ] {
            assert_eq!(gh.token_for(url), "", "{url}");
        }
    }

    #[test]
    fn given_githubs_json_nulls_are_empty_values() {
        let rel = parse_release(
            br#"{"tag_name":"v1.0.0","html_url":null,"published_at":null,"draft":true,
                "assets":[{"name":"a","url":"u","browser_download_url":"b","size":1}]} trailing"#,
        );
        let rel = rel.unwrap();
        assert!(rel.published_at.is_zero() && !rel.stable() && rel.version() == "1.0.0");
        assert_eq!(rel.asset("a").map(|a| a.api_url), Some("u".into()));
        assert!(rel.asset("b").is_none());
    }
}
