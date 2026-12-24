//! Release versions (semver 2.0) and the package managers that own an installed binary.

use std::cmp::Ordering;

struct Version<'a> {
    core: [u64; 3],
    pre: Vec<&'a str>,
}

fn parse(s: &str) -> Option<Version<'_>> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let s = s.split('+').next()?;
    let (core, pre) = match s.split_once('-') {
        Some((_, "")) => return None,
        Some((core, pre)) => (core, pre.split('.').collect()),
        None => (s, vec![]),
    };
    let mut parts = core.split('.').map(|p| {
        let plain = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        (plain && (p.len() == 1 || !p.starts_with('0')))
            .then(|| p.parse().ok())
            .flatten()
    });
    let core = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(Version { core, pre })
}

fn all(s: &str, ok: impl Fn(&u8) -> bool) -> bool {
    !s.is_empty() && s.as_bytes().iter().all(ok)
}

/// A build between releases: a `git describe` suffix or a Go pseudo-version.
fn dev_build(s: &str) -> bool {
    if s.ends_with("-dirty") {
        return true;
    }
    let hex = |b: &u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    let Some((head, last)) = s.rsplit_once('-') else {
        return false;
    };
    let commits = head.rsplit_once('-').map_or("", |(_, n)| n);
    if last.strip_prefix('g').is_some_and(|h| all(h, hex)) && all(commits, u8::is_ascii_digit) {
        return true;
    }
    let date = head.rsplit(['-', '.']).next().unwrap_or_default();
    last.len() == 12 && all(last, hex) && date.len() == 14 && all(date, u8::is_ascii_digit)
}

/// Whether `s` is X.Y.Z, with or without "v" and a prerelease. A development build is not, and
/// never checks for or installs releases.
pub fn is_release(s: &str) -> bool {
    parse(s).is_some() && !s.contains('+') && !dev_build(s)
}

/// Whether `s` has the form of a ytrack release tag.
pub fn is_tag(s: &str) -> bool {
    let Some(s) = s.strip_prefix('v') else {
        return false;
    };
    let (core, pre) = s.split_once('-').unwrap_or((s, "0"));
    core.split('.').count() == 3
        && core.split('.').all(|p| all(p, u8::is_ascii_digit))
        && all(pre, |b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
        })
}

/// Whether version `a` is newer than `b`; false when either is not a version.
pub fn newer(a: &str, b: &str) -> bool {
    let (Some(a), Some(b)) = (parse(a), parse(b)) else {
        return false;
    };
    let pre = match (a.pre.is_empty(), b.pre.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => a
            .pre
            .iter()
            .zip(&b.pre)
            .map(|(x, y)| compare_pre(x, y))
            .find(|o| o.is_ne())
            .unwrap_or(a.pre.len().cmp(&b.pre.len())),
    };
    a.core.cmp(&b.core).then(pre).is_gt()
}

/// Numeric identifiers sort before alphanumeric ones.
fn compare_pre(a: &str, b: &str) -> Ordering {
    match (a.parse::<i64>(), b.parse::<i64>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        _ => a.cmp(b),
    }
}

pub struct Manager {
    pub name: &'static str,
    /// The command that upgrades ytrack with it.
    pub command: &'static str,
}

/// The package manager whose install layout contains one of `paths` (the executable and its
/// symlink target).
pub fn manager(paths: [&str; 2]) -> Option<Manager> {
    for path in paths {
        let path = path.to_lowercase().replace('\\', "/");
        let within = |parts: &[&str]| parts.iter().any(|p| path.contains(p));
        if within(&[
            "/cellar/",
            "/caskroom/",
            "/opt/homebrew/",
            "/home/linuxbrew/.linuxbrew/",
            "/.linuxbrew/",
        ]) {
            return Some(Manager {
                name: "Homebrew",
                command: "brew upgrade brainervirus/tap/ytrack",
            });
        }
        if within(&["/scoop/apps/", "/scoop/shims/"]) {
            return Some(Manager {
                name: "Scoop",
                command: "scoop update ytrack",
            });
        }
        if within(&["/microsoft/winget/packages/", "/microsoft/winget/links/"]) {
            return Some(Manager {
                name: "WinGet",
                command: "winget upgrade ytrack",
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_two_versions_it_orders_them_as_semver() {
        let ascending = [
            "0.9.9",
            "0.10.1",
            "1.0.0-1",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-rc.2",
            "1.0.0-rc.10",
            "v1.0.0",
        ];
        for (i, a) in ascending.iter().enumerate() {
            for (j, b) in ascending.iter().enumerate() {
                assert_eq!(newer(a, b), i > j, "{a} > {b}");
            }
        }
        assert!(!newer("1.0", "0.1.0") && !newer("2.0.0", "dev") && !newer("01.0.0", "0.1.0"));
    }

    #[test]
    fn given_a_build_between_releases_it_is_not_a_release() {
        for s in ["0.10.1", "v0.10.1", "1.0.0-rc.1", "1.0.0-g12"] {
            assert!(is_release(s), "{s}");
        }
        for s in [
            "dev",
            "1.0",
            "0.8.0-dirty",
            "0.8.0-12-gabc1234",
            "0.8.0-12-gabc1234-dirty",
            "0.8.0+dirty",
            "0.0.0-20261125120000-de37268abcd1",
            "0.7.3-0.20261125120000-de37268abcd1",
        ] {
            assert!(!is_release(s), "{s}");
        }
    }

    #[test]
    fn given_a_redirect_target_only_a_release_tag_passes() {
        assert!(is_tag("v0.10.1") && is_tag("v1.0.0-rc.1"));
        assert!(
            !is_tag("0.10.1") && !is_tag("v1.0") && !is_tag("v1.0.0-") && !is_tag("v1.0.0/../x")
        );
    }

    #[test]
    fn given_a_managed_path_it_names_the_manager() {
        let name = |p| manager(["/usr/bin/ytrack", p]).map(|m| m.name);
        assert_eq!(
            name("/opt/homebrew/Caskroom/ytrack/1/ytrack"),
            Some("Homebrew")
        );
        assert_eq!(
            name(r"C:\Users\jd\scoop\apps\ytrack\current\ytrack.exe"),
            Some("Scoop")
        );
        assert_eq!(
            name(r"C:\Users\jd\AppData\Local\Microsoft\WinGet\Links\ytrack.exe"),
            Some("WinGet")
        );
        assert_eq!(name("/home/jd/.local/bin/ytrack"), None);
    }
}
