//! The durations and dates of work items, by workit's rules, and the time zone that decides "today".

use std::sync::OnceLock;

use jiff::civil::Date;
use jiff::tz::{TimeZone, TimeZoneDatabase};

use crate::config::{Config, env, os_error};
use crate::fault::{Fault, Result, quoted};
use crate::jq::days;

/// YouTrack stores minutes in 32 bits.
const MAX_MINUTES: u128 = i32::MAX as u128;
/// Decimals are summed exactly, in units of 1 / SCALE minutes: 1.1h is 66 minutes and 1.01h is
/// refused.
const SCALE_DIGITS: usize = 24;
const SCALE: u128 = 10u128.pow(SCALE_DIGITS as u32);

fn space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r')
}

/// The leading ASCII digits of `s` and the rest.
fn digits(s: &str) -> (&str, &str) {
    s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()))
}

/// A decimal number in units of 1 / SCALE, and whether digits past that were dropped. Anything over
/// the limit counts as just over it.
fn scaled(whole: &str, fraction: &str) -> (u128, bool) {
    let whole = whole.trim_start_matches('0');
    if whole.len() > 11 {
        return ((MAX_MINUTES + 1) * SCALE, false);
    }
    let fraction = fraction.trim_end_matches('0');
    let kept = &fraction[..fraction.len().min(SCALE_DIGITS)];
    let units = format!("{kept:0<SCALE_DIGITS$}").parse().unwrap_or(0);
    let whole: u128 = whole.parse().unwrap_or(0);
    (whole * SCALE + units, kept.len() < fraction.len())
}

/// The minutes in a duration such as 1h30m, 90m, 1.5h, "1 hour 30 minutes" or a bare 90. Parts add
/// up and case is ignored. Days and weeks are refused: their length depends on the work schedule.
pub fn parse_duration(s: &str) -> Result<i64> {
    let fail = |why: String| Err(Fault::Other(format!("invalid duration {}{why}", quoted(s))));
    // Go lowers a dotted capital I to a plain i, so MİN is a unit there.
    let text = s.trim().replace('İ', "i").to_lowercase();
    if text.is_empty() {
        return Err(Fault::Other(
            "empty duration; use e.g. 1h30m, 90m or 1.5h".into(),
        ));
    }
    let (mut total, mut dropped) = (0u128, false);
    if digits(&text).1.is_empty() {
        total = scaled(&text, "").0;
    } else {
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let (whole, mut after) = digits(rest);
            let mut fraction = "";
            if let Some((f, next)) = after.strip_prefix('.').map(digits)
                && !f.is_empty()
            {
                (fraction, after) = (f, next);
            }
            after = after.trim_start_matches(space);
            let end = after
                .find(|c: char| !c.is_ascii_lowercase())
                .unwrap_or(after.len());
            let (unit, next) = after.split_at(end);
            if whole.is_empty() || unit.is_empty() {
                return fail(": use hours and minutes, e.g. 1h30m, 90m or 1.5h".into());
            }
            let factor = match unit {
                "h" | "hr" | "hrs" | "hour" | "hours" => 60,
                "m" | "min" | "mins" | "minute" | "minutes" => 1,
                "d" | "w" => 0,
                u if u.starts_with("day") || u.starts_with("week") => 0,
                u => return fail(format!(": unknown unit {} (use h or m)", quoted(u))),
            };
            if factor == 0 {
                return fail(
                    ": days and weeks depend on the YouTrack work schedule; give hours or minutes"
                        .into(),
                );
            }
            let (units, cut) = scaled(whole, fraction);
            total = total.saturating_add(units * factor);
            dropped |= cut;
            rest = next.trim_start_matches(space);
        }
    }
    if total == 0 && !dropped {
        return fail(": it must be more than 0 minutes".into());
    }
    if total > MAX_MINUTES * SCALE || (dropped && total == MAX_MINUTES * SCALE) {
        return fail(": too long".into());
    }
    if dropped || !total.is_multiple_of(SCALE) {
        return fail(": it is not a whole number of minutes".into());
    }
    Ok(i64::try_from(total / SCALE).unwrap_or(i64::MAX))
}

/// Minutes as YouTrack shows them without a work schedule: "1h 30m", "45m", "2h".
pub fn format_minutes(minutes: i64) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// A period from its ISO 8601 form: P1W2DT4H30M is "1w 2d 4h 30m" and PT0S "0m".
fn iso_period(id: &str) -> Option<String> {
    let mut rest = id.strip_prefix('P')?;
    let mut parts = vec![];
    for unit in ['W', 'D', 'T', 'H', 'M', 'S'] {
        if unit == 'T' {
            // Without a T, an M would be months.
            match rest.strip_prefix(unit) {
                Some(clock) => rest = clock,
                None => break,
            }
            continue;
        }
        let (n, after) = digits(rest);
        let Some(after) = after.strip_prefix(unit).filter(|_| !n.is_empty()) else {
            continue;
        };
        rest = after;
        match n.trim_start_matches('0') {
            "" => {}
            _ if unit == 'S' => return None,
            n => parts.push(format!("{n}{}", unit.to_ascii_lowercase())),
        }
    }
    if !rest.is_empty() {
        return None;
    }
    if parts.is_empty() {
        parts.push("0m".into());
    }
    Some(parts.join(" "))
}

/// The text of a period or a duration in the units w, d, h and m, as an English instance shows it
/// and as --field takes it. YouTrack translates the units of its presentation, `shown` ("1s 2d" is a
/// week and two days in Spanish), but not the ID of a period, from which the text is made. The ID of
/// a work item's duration holds only its minutes: there `shown` stays when it is in those units, and
/// otherwise the minutes are given in hours and minutes. "" stays "".
pub fn plain_period(id: &str, shown: &str, minutes: i64) -> String {
    let plain = |c: char| c.is_ascii_digit() || "wdhm -".contains(c);
    iso_period(id).unwrap_or_else(|| {
        if shown.chars().all(plain) {
            shown.into()
        } else {
            format_minutes(minutes)
        }
    })
}

/// An existing YYYY-MM-DD day from 1970 on; one-digit months and days are fine.
pub fn parse_day(raw: &str) -> Option<Date> {
    let mut parts = raw.trim().split('-');
    let mut number = |lengths: std::ops::RangeInclusive<usize>| -> Option<i16> {
        let part = parts.next()?;
        let plain = part.bytes().all(|b| b.is_ascii_digit());
        (plain && lengths.contains(&part.len())).then(|| part.parse().ok())?
    };
    let (year, month, day) = (number(4..=4)?, number(1..=2)?, number(1..=2)?);
    if parts.next().is_some() || year < 1970 {
        return None;
    }
    Date::new(year, month.try_into().ok()?, day.try_into().ok()?).ok()
}

/// A day as YouTrack stores it: midnight UTC, whatever the time zone here.
pub fn day_ms(day: Date) -> i64 {
    days(day.year().into(), day.month().into(), day.day().into()) * 86_400_000
}

/// The day of a work item: "auto" or "" is today in `zone`, else YYYY-MM-DD.
pub fn work_date(raw: &str, now_ms: i64, zone: &TimeZone) -> Result<Date> {
    if matches!(raw, "" | "auto") {
        return jiff::Timestamp::from_millisecond(now_ms)
            .map(|t| zone.to_datetime(t).date())
            .map_err(|e| Fault::Other(e.to_string()));
    }
    parse_day(raw).ok_or_else(|| {
        let raw = quoted(raw);
        Fault::Other(format!("invalid date {raw}: use auto or YYYY-MM-DD"))
    })
}

/// Reads the first file of a zone among `folders`. jiff's own lookup lists the whole database first
/// and ignores case, which Go does not.
fn read_zone(name: &str, folders: &[String]) -> std::result::Result<TimeZone, String> {
    let mut first = None;
    for folder in folders {
        let why = match std::fs::read(format!("{folder}/{name}")) {
            Ok(data) => match TimeZone::tzif(name, &data) {
                Ok(zone) => return Ok(zone),
                Err(_) => "malformed time zone information".into(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => os_error(&e),
        };
        first.get_or_insert(why);
    }
    Err(first.unwrap_or_else(|| format!("unknown time zone {name}")))
}

/// Where the system keeps its zones; Windows has no such folder.
fn zone_folders() -> Vec<String> {
    if cfg!(windows) {
        return vec![];
    }
    ["share/zoneinfo", "share/lib/zoneinfo", "lib/locale/TZ"]
        .map(|f| format!("/usr/{f}"))
        .into_iter()
        .chain(["/etc/zoneinfo".into()])
        .collect()
}

/// The system's zone, which does not change while a command runs.
pub fn system() -> &'static TimeZone {
    static ZONE: OnceLock<TimeZone> = OnceLock::new();
    ZONE.get_or_init(find_system)
}

/// $TZ as Go reads it (a name or a file, else UTC), or /etc/localtime.
#[cfg(unix)]
fn find_system() -> TimeZone {
    let zone = match std::env::var("TZ") {
        Err(_) => read_zone("localtime", &["/etc".into()]),
        Ok(tz) => match tz.strip_prefix(':').unwrap_or(&tz) {
            "" | "UTC" => return TimeZone::UTC,
            file if file.starts_with('/') => read_zone(file, &[String::new()]),
            name => read_zone(name, &zone_folders()),
        },
    };
    zone.unwrap_or(TimeZone::UTC)
}

/// The zone of the Windows settings. Go does not read $TZ there.
#[cfg(not(unix))]
fn find_system() -> TimeZone {
    TimeZone::try_system_with_tz_env(None).unwrap_or(TimeZone::UTC)
}

/// A zone of the database inside this program, which only the Windows build has. Its lookup ignores
/// case, which Go's does not.
fn bundled(name: &str) -> Option<TimeZone> {
    let zone = TimeZoneDatabase::bundled().get(name).ok()?;
    (zone.iana_name() == Some(name) && !zone.is_unknown()).then_some(zone)
}

/// The zone called `name`, from $ZONEINFO, the system's database or the bundled one.
fn named(name: &str) -> std::result::Result<TimeZone, String> {
    if name.contains("..") || name.starts_with(['/', '\\']) {
        return Err("time: invalid location name".into());
    }
    let own = env("ZONEINFO");
    let mut folders = zone_folders();
    if !own.is_empty() {
        folders.insert(0, own);
    }
    read_zone(name, &folders).or_else(|why| bundled(name).ok_or(why))
}

/// config.yml's timezone, else the system's.
pub fn zone(c: &Config) -> Result<TimeZone> {
    match c.timezone().trim() {
        "" | "Local" => Ok(system().clone()),
        "UTC" => Ok(TimeZone::UTC),
        name => named(name).map_err(|why| {
            let shown = quoted(c.timezone());
            Fault::Other(format!("invalid timezone {shown} in config.yml: {why}"))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_durations_it_adds_their_parts_exactly() {
        for (text, minutes) in [
            ("90", 90),
            ("1h30m", 90),
            (" 1 Hour 30 minutes ", 90),
            ("1.5h", 90),
            ("1.1h", 66),
            ("0.5m 0.5m", 1),
            ("2 M\u{130}N", 2),
            ("2147483647", i64::from(i32::MAX)),
        ] {
            assert_eq!(parse_duration(text).unwrap(), minutes, "{text}");
        }
    }

    #[test]
    fn given_other_durations_it_says_what_is_wrong() {
        for (text, why) in [
            (" ", "empty duration"),
            ("0", "more than 0"),
            ("1.01h", "whole number"),
            ("0.0000000000000000000000000000001h", "whole number"),
            ("2147483648", "too long"),
            ("2147483647.0000000000000000000000001m", "too long"),
            ("99999999999999999999999999999999999999999999h", "too long"),
            ("1d", "days and weeks"),
            ("2 weeks", "days and weeks"),
            ("1x", "unknown unit \"x\""),
            ("1h30", "use hours and minutes"),
            ("1.h", "use hours and minutes"),
            ("-5m", "use hours and minutes"),
        ] {
            let f = parse_duration(text).unwrap_err();
            assert!(f.message().contains(why), "{text}: {}", f.message());
        }
    }

    #[test]
    fn given_a_period_in_any_language_it_is_in_the_units_a_field_takes() {
        for (id, shown, minutes, want) in [
            ("P1W2DT4H30M", "1w 2d 4h 30m", 3630, "1w 2d 4h 30m"),
            ("P1W2DT4H30M", "1s 2d 4h 30m", 3630, "1w 2d 4h 30m"),
            ("P60WT1M", "60s 1m", 144_001, "60w 1m"),
            ("PT0S", "0 мин", 0, "0m"),
            ("P3D", "3 д", 1440, "3d"),
            // Months and seconds are not known.
            ("P1M", "1w", 2400, "1w"),
            ("PT5S", "", 0, ""),
            // Durations, whose ID is their minutes.
            ("1590", "26h 30m", 1590, "26h 30m"),
            ("480", "1d", 480, "1d"),
            ("1590", "26 ч 30 мин", 1590, "26h 30m"),
            // Without an ID, or a text.
            ("", "1s 2d", 3360, "56h"),
            ("", "", 90, ""),
        ] {
            assert_eq!(plain_period(id, shown, minutes), want, "{id} {shown}");
        }
    }

    #[test]
    fn given_days_it_takes_only_those_that_exist() {
        assert_eq!(day_ms(parse_day("2026-1-5").unwrap()), 1_767_571_200_000);
        assert_eq!(
            day_ms(parse_day("9999-12-31").unwrap()),
            253_402_214_400_000
        );
        for bad in [
            "2026-02-30",
            "1969-12-31",
            "26-01-05",
            "2026-1",
            "2026-01-05-1",
            "+026-1-5",
        ] {
            assert!(parse_day(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn given_auto_the_zone_decides_the_day() {
        let zone = |hours| TimeZone::fixed(jiff::tz::offset(hours));
        let late = 1_767_571_200_000 - 3_600_000;
        assert_eq!(work_date("auto", late, &zone(0)).unwrap().day(), 4);
        assert_eq!(work_date("", late, &zone(2)).unwrap().day(), 5);
    }
}
