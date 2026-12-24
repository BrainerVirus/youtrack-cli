//! gojq's time functions, with the formats of itchyny/timefmt-go v0.1.9 (MIT; see NOTICE).

use crate::fault::quoted;

use super::value::Val::{self, Arr, Float, Int, Str};
use super::value::{Answer, arr, failed, refuse, refuse1};

#[derive(Clone, Debug)]
pub struct Time {
    /// Seconds since 1970 in UTC.
    pub unix: i64,
    pub nanos: i64,
    /// Seconds east of UTC.
    pub offset: i64,
    pub zone: String,
}

pub struct Civil {
    pub year: i64,
    /// From 1.
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    /// From 0, Sunday.
    pub weekday: i64,
    /// From 1.
    pub yearday: i64,
}

/// Days since 1970 of a date; a month out of range moves the year.
pub fn days(year: i64, month: i64, day: i64) -> i64 {
    let (year, month) = (
        year + (month - 1).div_euclid(12),
        (month - 1).rem_euclid(12) + 1,
    );
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

impl Time {
    pub fn utc(unix: i64, nanos: i64) -> Time {
        Time {
            unix,
            nanos,
            offset: 0,
            zone: "UTC".into(),
        }
    }

    fn local(self) -> Time {
        let (offset, zone) = local_zone(self.unix);
        Time {
            offset,
            zone,
            ..self
        }
    }

    pub fn civil(&self) -> Civil {
        let secs = self.unix + self.offset;
        let (day_number, sec) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
        let z = day_number + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        Civil {
            year,
            month,
            day: doy - (153 * mp + 2) / 5 + 1,
            hour: sec / 3600,
            minute: sec / 60 % 60,
            second: sec % 60,
            weekday: (day_number + 4).rem_euclid(7),
            yearday: day_number - days(year, 1, 1) + 1,
        }
    }
}

/// The system's UTC offset and zone name at a time.
pub fn local_zone(unix: i64) -> (i64, String) {
    let Ok(at) = jiff::Timestamp::from_second(unix) else {
        return (0, "UTC".into());
    };
    let system = jiff::tz::TimeZone::system();
    let info = system.to_offset_info(at);
    (info.offset().seconds().into(), info.abbreviation().into())
}

fn whole_day(hour: i64, minute: i64, second: i64) -> i64 {
    hour * 3600 + minute * 60 + second
}

fn from_epoch(v: f64, local: bool) -> Result<Time, String> {
    let (secs, part) = (v.floor(), v - v.floor());
    // The years a time can have in Go; a NaN is in no range.
    if !(-6.7e16..6.7e16).contains(&secs) {
        return Err("number of seconds is out of range".into());
    }
    let t = Time::utc(secs as i64, (part * 1e9) as i64);
    Ok(if local { t.local() } else { t })
}

fn from_array(a: &[Val], local: bool) -> Result<Time, String> {
    let mut n = [0i64; 8];
    let mut nanos = 0;
    for (i, (n, v)) in n.iter_mut().zip(a).enumerate() {
        let Some(f) = v.float() else {
            return Err("expected an array of 8 numbers".into());
        };
        if !(-9.2e18..9.2e18).contains(&f) {
            return Err("number is out of range".into());
        }
        *n = v.int().unwrap_or_default();
        if i == 5 {
            *n = f.floor() as i64;
            nanos = ((f - f.floor()) * 1e9) as i64;
        }
    }
    let [year, month, day, hour, minute, second, ..] = n;
    let unix = days(year, month + 1, day) * 86_400 + whole_day(hour, minute, second);
    if !local {
        return Ok(Time::utc(unix, nanos));
    }
    // The offset depends on the time it gives.
    let guess = unix - local_zone(unix).0;
    let unix = unix - local_zone(guess).0;
    Ok(Time::utc(unix, nanos).local())
}

fn to_array(t: &Time) -> Val {
    let c = t.civil();
    arr(vec![
        Int(c.year),
        Int(c.month - 1),
        Int(c.day),
        Int(c.hour),
        Int(c.minute),
        Float(c.second as f64 + t.nanos as f64 / 1e9),
        Int(c.weekday),
        Int(c.yearday - 1),
    ])
}

pub fn call(name: &str, v: &Val, a: &[Val]) -> Answer {
    let epoch = |t: &Time| Float(t.unix as f64 + t.nanos as f64 / 1e9);
    match name {
        "now" => {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            Ok(Float(now.map_or(0.0, |d| d.as_secs_f64())))
        }
        "gmtime" | "localtime" => match v.float() {
            None => refuse(name, v),
            Some(f) => match from_epoch(f, name == "localtime") {
                Ok(t) => Ok(to_array(&t)),
                Err(e) => failed(name, v, &e),
            },
        },
        "mktime" => match v {
            Arr(items) => match from_array(items, false) {
                Ok(t) => Ok(epoch(&t)),
                Err(e) => failed(name, v, &e),
            },
            v => refuse(name, v),
        },
        "strptime" => {
            let (Str(s), Str(f)) = (v, &a[0]) else {
                return refuse1(name, v, &a[0]);
            };
            parse(s, f).map(|t| to_array(&t)).or_else(|e| {
                let why = format!("failed to parse {} with {}: {e}", quoted(s), quoted(f));
                failed(&format!("{name}({})", a[0].preview()), v, &why)
            })
        }
        _ => {
            let Str(f) = &a[0] else {
                return refuse1(name, v, &a[0]);
            };
            let local = name == "strflocaltime";
            let t = match (v.float(), v) {
                (Some(n), _) => from_epoch(n, local),
                (None, Arr(items)) => from_array(items, local),
                _ => return refuse1(name, v, &a[0]),
            };
            match t {
                Ok(t) => Ok(format(&t, f).into()),
                Err(e) => failed(&format!("{name}({})", a[0].preview()), v, &e),
            }
        }
    }
}

pub const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
pub const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// The conversions a combined one stands for.
fn combined(c: char) -> Option<&'static str> {
    Some(match c {
        'c' => "a b e H:M:S Y",
        '+' => "a b e H:M:S Z Y",
        'v' => "e-b-Y",
        'r' => "I:M:S p",
        'F' => "Y-m-d",
        'D' | 'x' => "m/d/y",
        'T' | 'X' => "H:M:S",
        'R' => "H:M",
        _ => return None,
    })
}

#[derive(Clone, Copy, Default)]
struct Style {
    width: usize,
    /// '-' for none, or the character asked for with _ or 0.
    pad: Option<char>,
    upper: bool,
    swap: bool,
}

impl Style {
    fn number(&self, n: i64, least: usize, usual: char) -> String {
        let pad = self.pad.unwrap_or(usual);
        if pad == '-' {
            return n.to_string();
        }
        let width = if self.width > 0 {
            self.width.max(least.min(3))
        } else {
            least
        };
        let digits = n.unsigned_abs().to_string();
        let sign = if n < 0 { "-" } else { "" };
        let fill: String =
            std::iter::repeat_n(pad, width.saturating_sub(digits.len() + sign.len())).collect();
        if pad == '0' {
            format!("{sign}{fill}{digits}")
        } else {
            format!("{fill}{sign}{digits}")
        }
    }

    fn text(&self, s: &str) -> String {
        let pad = self.pad.unwrap_or(' ');
        let fill: String = match pad {
            '-' => String::new(),
            pad => std::iter::repeat_n(pad, self.width.saturating_sub(s.len())).collect(),
        };
        let shouting = s.as_bytes().get(1).or(s.as_bytes().first());
        let s = if self.swap && shouting.is_some_and(|b| *b < b'a') {
            s.to_ascii_lowercase()
        } else if self.swap || self.upper {
            s.to_ascii_uppercase()
        } else {
            s.into()
        };
        fill + &s
    }
}

/// The ISO 8601 year and week.
fn iso_week(c: &Civil) -> (i64, i64) {
    let thursday = days(c.year, 1, 1) + c.yearday - 1 + 3 - (c.weekday + 6) % 7;
    let own = Time::utc(thursday * 86_400, 0).civil();
    (own.year, (own.yearday - 1) / 7 + 1)
}

fn zone_offset(offset: i64, colons: usize, style: Style) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let n = offset.abs();
    let (hour, minute, second) = (n / 3600, n / 60 % 60, n % 60);
    let mut rest = String::new();
    if colons <= 2 || n % 3600 != 0 {
        let colon = if colons > 0 { ":" } else { "" };
        rest = format!("{colon}{minute:02}");
        if colons == 2 || (colons == 3 && second != 0) {
            rest += &format!(":{second:02}");
        }
    }
    let pad = style.pad.unwrap_or('0');
    if pad == '-' {
        return format!("{sign}{hour}{rest}");
    }
    let width = style.width.saturating_sub(rest.len() + 1).max(2);
    if pad == '0' {
        format!("{sign}{hour:0width$}{rest}")
    } else {
        let hour = format!("{sign}{hour}");
        let width = width + 1;
        format!("{hour:>width$}{rest}")
    }
}

pub fn format(t: &Time, format: &str) -> String {
    let c = t.civil();
    let mut out = String::new();
    let mut rest = format;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let whole = &rest[at..];
        let mut style = Style::default();
        let mut at = 1;
        // Flags and a width, in any order.
        let conversion = loop {
            let Some(f) = whole[at..].chars().next() else {
                break None;
            };
            match f {
                '-' => style.pad = Some('-'),
                '_' => style.pad = Some(' '),
                '0' => style.pad = Some('0'),
                '^' => style.upper = true,
                '#' => style.swap = true,
                '1'..='9' => {
                    let len = whole[at..].bytes().take_while(u8::is_ascii_digit).count();
                    let width = whole[at..at + len].parse().unwrap_or(1024);
                    style.width = 1024.min(width);
                    if style.pad == Some('-') {
                        style.pad = Some(' ');
                    }
                    at += len;
                    continue;
                }
                f => break Some(f),
            }
            at += 1;
        };
        let Some(mut f) = conversion else {
            // Unfinished: printed as it is.
            out.push_str(&style.text(whole));
            return out;
        };
        let mut colons = 0;
        if f == ':' {
            colons = whole[at..].bytes().take_while(|b| *b == b':').count();
            if colons > 3 || !whole[at + colons..].starts_with('z') {
                let end = at + colons;
                out.push_str(&style.text(&whole[..end]));
                rest = &whole[end..];
                continue;
            }
            at += colons;
            f = 'z';
        }
        rest = &whole[at + f.len_utf8()..];
        match combined(f) {
            Some(parts) => {
                let mut own = Style {
                    upper: style.upper,
                    swap: style.swap && matches!(f, 'F' | 'D' | 'x' | 'T' | 'X' | 'R'),
                    ..Style::default()
                };
                for p in parts.chars() {
                    if p.is_ascii_alphabetic() {
                        out.push_str(&convert(t, &c, p, 0, own).unwrap_or_default());
                        own.width = 0;
                    } else {
                        out.push(p);
                    }
                }
            }
            None => match convert(t, &c, f, colons, style) {
                Some(s) => out.push_str(&s),
                None => {
                    let shown = &whole[..at];
                    let less = Style {
                        width: style.width.saturating_sub(1),
                        ..style
                    };
                    out.push_str(&less.text(shown));
                    out.push(f);
                }
            },
        }
    }
    out + rest
}

fn convert(t: &Time, c: &Civil, f: char, colons: usize, mut s: Style) -> Option<String> {
    let month = MONTHS[(c.month - 1) as usize];
    let day = DAYS[c.weekday as usize];
    let hour = if c.hour % 12 == 0 { 12 } else { c.hour % 12 };
    Some(match f {
        'Y' => s.number(c.year, 4, '0'),
        'y' => s.number((c.year % 100).abs(), 2, '0'),
        'C' => s.number(c.year / 100, 2, '0'),
        'g' => s.number((iso_week(c).0 % 100).abs(), 2, '0'),
        'G' => s.number(iso_week(c).0, 4, '0'),
        'm' => s.number(c.month, 2, '0'),
        'B' => s.text(month),
        'b' | 'h' => s.text(&month[..3]),
        'A' => s.text(day),
        'a' => s.text(&day[..3]),
        'w' => s.number(c.weekday, 1, '0'),
        'u' => s.number(if c.weekday == 0 { 7 } else { c.weekday }, 1, '0'),
        'V' => s.number(iso_week(c).1, 2, '0'),
        'U' => s.number((c.yearday + 6 - c.weekday) / 7, 2, '0'),
        'W' => s.number((c.yearday + 6 - (c.weekday + 6) % 7) / 7, 2, '0'),
        'e' => s.number(c.day, 2, ' '),
        'd' => s.number(c.day, 2, '0'),
        'j' => s.number(c.yearday, 3, '0'),
        'k' => s.number(c.hour, 2, ' '),
        'H' => s.number(c.hour, 2, '0'),
        'l' => s.number(hour, 2, ' '),
        'I' => s.number(hour, 2, '0'),
        'p' | 'P' => {
            if f == 'P' {
                s.swap = !s.upper && !s.swap;
            }
            s.text(if c.hour < 12 { "AM" } else { "PM" })
        }
        'M' => s.number(c.minute, 2, '0'),
        'S' => s.number(c.second, 2, '0'),
        's' => s.number(t.unix, 1, ' '),
        'f' => s.number(t.nanos / 1000, 6, '0'),
        'Z' if !t.zone.is_empty() => s.text(&t.zone),
        'z' | 'Z' => zone_offset(t.offset, colons, s),
        't' => s.text("\t"),
        'n' => s.text("\n"),
        '%' => s.text("%"),
        _ => return None,
    })
}

/// Reads text by a format. `at` moves along it.
struct Scan<'a> {
    text: &'a [u8],
    at: usize,
}

impl Scan<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn number(&mut self, size: usize, range: (i64, i64), f: char) -> Result<i64, String> {
        let start = self.at;
        let mut n = 0i64;
        while self.at < start + size
            && let Some(d @ b'0'..=b'9') = self.peek()
        {
            n = n.saturating_mul(10).saturating_add(i64::from(d - b'0'));
            self.at += 1;
        }
        if self.at == start || n < range.0 || n > range.1 {
            return Err(format!("cannot parse \"%{f}\""));
        }
        Ok(n)
    }

    fn sign(&mut self) -> i64 {
        if self.peek() == Some(b'-') {
            self.at += 1;
            return -1;
        }
        1
    }

    fn blank(&mut self) {
        if self.peek() == Some(b' ') {
            self.at += 1;
        }
    }

    /// Which name is next, from 1.
    fn name(&mut self, names: &[&str], short: bool, f: char) -> Result<i64, String> {
        for (i, n) in names.iter().enumerate() {
            let n = if short { &n[..3] } else { n };
            let next = self.text.get(self.at..self.at + n.len());
            if next.is_some_and(|t| t.eq_ignore_ascii_case(n.as_bytes())) {
                self.at += n.len();
                return Ok(i as i64 + 1);
            }
        }
        Err(format!("cannot parse \"%{f}\""))
    }

    /// ±hh:mm or Z.
    fn offset(&mut self, colons: usize) -> Result<i64, String> {
        let shown = ":".repeat(colons);
        let bad = || Err(format!("cannot parse \"%{shown}z\""));
        let sign = match self.peek() {
            Some(b'Z') => {
                self.at += 1;
                return Ok(0);
            }
            Some(b'+') => 1,
            Some(b'-') => -1,
            _ => return bad(),
        };
        self.at += 1;
        let two = |s: &mut Self, most| {
            let start = s.at;
            let n = s
                .number(2, (0, most), 'z')
                .ok()
                .filter(|_| s.at == start + 2);
            if n.is_none() {
                s.at = start;
            }
            n
        };
        let Some(hour) = two(self, 23) else {
            return bad();
        };
        let colon = self.peek() == Some(b':');
        if colon {
            self.at += 1;
        } else if colons == 1 || colons == 2 {
            return Err(format!("expected ':' for \"%{shown}z\""));
        }
        let Some(minute) = two(self, 59) else {
            if colons == 3 || (colons == 0 && !colon) {
                return Ok(sign * hour * 3600);
            }
            return bad();
        };
        let mut second = 0;
        if colons > 1 || (colons == 0 && colon) {
            if self.peek() == Some(b':') {
                self.at += 1;
                match two(self, 59) {
                    Some(n) => second = n,
                    None if colons == 2 => return bad(),
                    None => self.at -= 1,
                }
            } else if colons == 2 {
                return Err(format!("expected ':' for \"%{shown}z\""));
            }
        }
        Ok(sign * whole_day(hour, minute, second))
    }

    /// A zone abbreviation; those that are not the system's count as UTC, as in Go.
    fn zone(&mut self) -> Result<i64, String> {
        let start = self.at;
        let bad = || Err("cannot parse \"%Z\"".to_string());
        let signed = matches!(self.peek(), Some(b'+' | b'-'));
        if signed {
            self.at += 1;
        }
        while self.peek().is_some_and(|b| {
            if signed {
                b.is_ascii_digit()
            } else {
                b.is_ascii_uppercase()
            }
        }) {
            self.at += 1;
        }
        let name = String::from_utf8_lossy(&self.text[start..self.at]).into_owned();
        if signed {
            return match name.parse::<i64>() {
                Ok(n) if name.len() == 3 && n.abs() < 24 => Ok(n * 3600),
                _ => bad(),
            };
        }
        let known = match name.len() {
            3 => true,
            4 => name.ends_with('T') || name == "WITA",
            5 => name.ends_with('T'),
            _ => false,
        };
        if !known {
            return bad();
        }
        if name == "UTC" {
            return Ok(0);
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs() as i64);
        // Summer and winter.
        let zones = [now, now + 182 * 86_400].map(local_zone);
        Ok(zones.iter().find(|z| z.1 == name).map_or(0, |z| z.0))
    }
}

fn parse(text: &str, format: &str) -> Result<Time, String> {
    let mut s = Scan {
        text: text.as_bytes(),
        at: 0,
    };
    let (mut year, mut month, mut day) = (1900, 1, 0);
    let (mut hour, mut minute, mut second, mut nanos) = (0, 0, 0, 0);
    let (mut week, mut weekday, mut yearday, mut half) = (0, 0, 0, 0);
    let mut century = None;
    let mut week_start = None;
    let (mut iso, mut unix) = (false, false);
    let mut offset = 0;
    let mut queue: Vec<(char, bool)> = vec![];
    let mut rest = format.chars();
    loop {
        // A combined conversion is replaced by its parts.
        let (f, conversion) = match queue.pop() {
            Some(next) => next,
            None => match rest.next() {
                None => break,
                Some('%') => match rest.next() {
                    None => return Err("stray \"%\"".into()),
                    Some(f) => (f, true),
                },
                Some(f) => (f, false),
            },
        };
        if !conversion {
            let mut own = [0; 4];
            let own = f.encode_utf8(&mut own).as_bytes();
            if !s.text[s.at..].starts_with(own) {
                return Err(format!("expected '{f}'"));
            }
            s.at += own.len();
            continue;
        }
        if let Some(parts) = combined(f) {
            queue.extend(parts.chars().rev().map(|p| (p, p.is_ascii_alphabetic())));
            continue;
        }
        match f {
            'G' | 'Y' => {
                iso |= f == 'G';
                year = s.sign() * s.number(4, (0, 9999), f)?;
            }
            'g' | 'y' => {
                iso |= f == 'g';
                let n = s.number(2, (0, 99), f)?;
                year = n + if n < 69 { 2000 } else { 1900 };
            }
            'C' => {
                if s.sign() < 0 {
                    return Err("negative century is not supported for \"%C\"".into());
                }
                century = Some(s.number(2, (0, 99), f)?);
            }
            'm' => month = s.number(2, (1, 12), f)?,
            'B' => month = s.name(&MONTHS, false, f)?,
            'b' | 'h' => month = s.name(&MONTHS, true, f)?,
            'A' => weekday = s.name(&DAYS, false, f)?,
            'a' => weekday = s.name(&DAYS, true, f)?,
            'w' => weekday = s.number(1, (0, 6), f)? + 1,
            'u' => weekday = s.number(1, (1, 7), f)? % 7 + 1,
            'V' | 'U' | 'W' => {
                week = s.number(2, (i64::from(f == 'V'), 53), f)?;
                let (start, first) = match f {
                    'V' => (4, 2),
                    'U' => (0, 1),
                    _ => (1, 2),
                };
                week_start = Some(start);
                if weekday == 0 {
                    weekday = first;
                }
            }
            'e' | 'd' => {
                if f == 'e' {
                    s.blank();
                }
                day = s.number(2, (1, 31), f)?;
            }
            'j' => yearday = s.number(3, (1, 366), f)?,
            'k' | 'H' => {
                if f == 'k' {
                    s.blank();
                }
                hour = s.number(2, (0, 23), f)?;
            }
            'l' | 'I' => {
                if f == 'l' {
                    s.blank();
                }
                hour = s.number(2, (1, 12), f)? % 12;
            }
            'P' | 'p' => half = s.name(&["AM", "PM"], false, f)?,
            'M' => minute = s.number(2, (0, 59), f)?,
            'S' => second = s.number(2, (0, 60), f)?,
            's' => {
                let sign = s.sign();
                let n = sign * s.number(20, (0, 67_767_976_233_532_799), f)?;
                let c = Time::utc(n, 0).civil();
                (year, month, day) = (c.year, c.month, c.day);
                (hour, minute, second) = (c.hour, c.minute, c.second);
                unix = true;
            }
            'f' => {
                let start = s.at;
                let n = s.number(6, (0, 999_999), f)?;
                nanos = n * 10i64.pow(6 - (s.at - start) as u32) * 1000;
            }
            'Z' => {
                offset = s.zone()?;
            }
            'z' => offset = s.offset(0)?,
            ':' => {
                let mut colons = 1;
                let mut next = rest.next();
                while next == Some(':') && colons < 3 {
                    colons += 1;
                    next = rest.next();
                }
                if next != Some('z') {
                    let shown = ":".repeat(colons);
                    return Err(format!("expected 'z' after \"%{shown}\""));
                }
                offset = s.offset(colons)?;
            }
            't' | 'n' => {
                let start = s.at;
                while s.peek().is_some_and(|b| b == 11 || b.is_ascii_whitespace()) {
                    s.at += 1;
                }
                if s.at == start {
                    return Err(format!("expected a space for \"%{f}\""));
                }
            }
            '%' => {
                if s.peek() != Some(b'%') {
                    return Err("expected '%'".into());
                }
                s.at += 1;
            }
            f => return Err(format!("unexpected format \"%{f}\"")),
        }
    }
    if s.at < text.len() {
        return Err(format!("unparsed string {}", quoted(&text[s.at..])));
    }
    if half > 0 {
        hour = hour % 12 + (half - 1) * 12;
    }
    if let Some(c) = century {
        year = c * 100 + year % 100;
    }
    let clock = whole_day(hour, minute, second);
    let at = |days: i64, offset: i64| Time::utc(days * 86_400 + clock - offset, nanos);
    let use_year = |what: &str| Err(format!("use \"%Y\" to parse non-ISO year{what}"));
    if day == 0 && yearday > 0 {
        if iso {
            return use_year(" for \"%j\"");
        }
        return Ok(at(days(year, 1, yearday), offset));
    }
    if day == 0 && (iso || week_start.is_some()) {
        let start = match week_start {
            Some(start) => start,
            None => {
                week = 1;
                if weekday == 0 {
                    weekday = 2;
                }
                4
            }
        };
        if (start == 4) != iso {
            return if iso {
                use_year(" for \"%U\" or \"%W\"")
            } else {
                Err("use \"%G\" to parse ISO year for \"%V\"".into())
            };
        }
        if start > 0 && weekday == 1 {
            week += 1;
        }
        let first = (days(year, 1, -start) + 4).rem_euclid(7);
        let day = week * 7 - start - first + weekday - 1;
        return Ok(at(days(year, 1, day), offset));
    }
    if iso {
        return use_year("");
    }
    Ok(at(
        days(year, month, day.max(1)),
        if unix { 0 } else { offset },
    ))
}
