//! Which ytrack version is newer, and whether one is a release.

use std::cmp::Ordering;

struct Version<'a> {
    core: [i64; 3],
    pre: Vec<&'a str>,
}

/// MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD], with or without "v".
fn parse(s: &str) -> Option<Version<'_>> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let s = s.split('+').next().unwrap_or_default();
    let (core, pre) = match s.split_once('-') {
        Some((_, "")) => return None,
        Some((core, pre)) => (core, pre.split('.').collect()),
        None => (s, vec![]),
    };
    let numbers: Vec<i64> = core
        .split('.')
        .map(|p| {
            p.parse()
                .ok()
                .filter(|n| *n >= 0 && (p.len() == 1 || !p.starts_with('0')))
        })
        .collect::<Option<_>>()?;
    Some(Version {
        core: numbers.try_into().ok()?,
        pre,
    })
}

/// Whether `s` ends as the version of a build made between releases: `git describe --tags --dirty`
/// (0.8.0-12-gabc1234, 0.8.0-dirty) or a Go pseudo-version (0.7.3-0.20261125120000-de37268abcd1).
fn is_dev_build(s: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if s.ends_with("-dirty") {
        return true;
    }
    let Some((head, last)) = s.rsplit_once('-') else {
        return false;
    };
    let described = last.strip_prefix('g').is_some_and(hex)
        && head.rsplit_once('-').is_some_and(|(_, n)| digits(n));
    let stamped = last.len() == 12
        && hex(last)
        && head
            .rsplit_once(['-', '.'])
            .is_some_and(|(_, time)| time.len() == 14 && digits(time));
    described || stamped
}

/// Whether `s` is a release or a prerelease. A development build never rewrites installed copies.
pub fn is_release(s: &str) -> bool {
    parse(s).is_some() && !s.contains('+') && !is_dev_build(s)
}

/// Whether `a` is newer than `b`; false when either is not a version.
pub fn newer(a: &str, b: &str) -> bool {
    let (Some(a), Some(b)) = (parse(a), parse(b)) else {
        return false;
    };
    let pre = || match (a.pre.is_empty(), b.pre.is_empty()) {
        // A prerelease sorts before its release.
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            let parts = a.pre.iter().zip(&b.pre).map(|(a, b)| compare_pre(a, b));
            parts
                .fold(Ordering::Equal, Ordering::then)
                .then(a.pre.len().cmp(&b.pre.len()))
        }
    };
    a.core.cmp(&b.core).then_with(pre) == Ordering::Greater
}

fn compare_pre(a: &str, b: &str) -> Ordering {
    match (a.parse::<i64>(), b.parse::<i64>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_version_only_releases_and_prereleases_count_as_releases() {
        for v in ["0.8.0", "v0.8.0", "1.10.0", "v1.2.0-rc.1", "1.2.0-beta"] {
            assert!(is_release(v), "{v}");
        }
        for v in [
            "0.8.0-12-gabc1234",
            "0.8.0-12-gabc1234-dirty",
            "v0.8.0-dirty",
            "1.2.0-rc.1-3-gabc1234",
            "0.8.0+dirty",
            "0.7.3-0.20261125120000-de37268abcd1",
            "0.0.0-20261125120000-de37268abcd1",
            "v0.7.3-0.20261125120000-de37268abcd1+dirty",
            "abc1234",
            "dev",
            "",
            "1.2",
            "1.2.3.4",
            "01.2.0",
            "1.2.0-",
        ] {
            assert!(!is_release(v), "{v}");
        }
    }

    #[test]
    fn given_two_versions_it_orders_them_as_semver() {
        let ascending = [
            "1.1.9",
            "1.2.0-1",
            "1.2.0-beta",
            "1.2.0-rc",
            "1.2.0-rc.9",
            "1.2.0-rc.10",
            "1.2.0",
            "v1.10.0",
        ];
        for (i, a) in ascending.iter().enumerate() {
            for (j, b) in ascending.iter().enumerate() {
                assert_eq!(newer(a, b), i > j, "{a} {b}");
            }
        }
        assert!(!newer("1.2.0", "dev") && !newer("dev", "1.2.0") && !newer("1.2", "1.1.0"));
    }
}
