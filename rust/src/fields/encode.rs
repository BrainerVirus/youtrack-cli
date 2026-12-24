//! Turning the text after `Name=` into a write, and checking that a write took effect. This decides
//! what is written to people's issues: whatever is not certain is refused, never guessed.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

use crate::fault::{Fault, Result, quoted};
use crate::fold::{lower, same_text};
use crate::issue::model::{Field, Value as Read};
use crate::output::rfc3339;
use crate::worktime::day_ms;

use super::define::{Definition, Kind, User};
use super::resolve::{Pick, did_you_mean, pick_user, pick_value, user_key, value_key};
use super::wire::push_str;

/// How many valid values an error lists.
const MAX_LISTED: usize = 20;

/// One value as it is sent.
#[derive(Debug, PartialEq)]
pub enum Item {
    Name(String),
    Login(String),
    Text(String),
    /// A string field's value.
    Plain(String),
    Int(i64),
    Float(f64),
}

#[derive(Debug, PartialEq)]
pub enum Value {
    Clear,
    One(Item),
    Many(Vec<Item>),
}

#[derive(Debug, PartialEq)]
pub enum How {
    /// Through the REST API, as an IssueCustomField of this $type.
    Rest(&'static str, Value),
    /// A period such as 1w2d, set by a YouTrack command so that the instance's own work schedule
    /// turns days and weeks into minutes.
    Period(String),
}

/// How one custom field is set.
#[derive(Debug, PartialEq)]
pub struct Write {
    pub name: String,
    pub how: How,
}

/// What encoding needs beyond the definition.
pub struct Context<'a> {
    /// The zone of a date and time without an offset.
    pub zone: &'a TimeZone,
    /// Is told each value written in place of the text typed.
    pub note: &'a mut dyn FnMut(&str),
    /// The current user's login.
    pub me: &'a mut dyn FnMut() -> Result<String>,
}

/// A value a field does not accept.
#[derive(Default)]
struct Refusal<'a> {
    hint: String,
    /// The values the field accepts; not listed when the value is ambiguous.
    valid: Vec<&'a str>,
    suggest: Vec<String>,
    ambiguous: bool,
}

impl Refusal<'_> {
    fn of<T>(self, field: &str, value: &str) -> Result<T> {
        let mut msg = format!(
            "invalid value {} for field {}",
            quoted(value),
            quoted(field)
        );
        if !self.hint.is_empty() {
            msg += &format!(": {}", self.hint);
        }
        if !self.suggest.is_empty() {
            msg += &format!("; {}", did_you_mean(&self.suggest));
        }
        if !self.valid.is_empty() && !self.ambiguous {
            msg += if self.suggest.is_empty() { "; " } else { " " };
            msg += "valid values:";
            for v in self.valid.iter().take(MAX_LISTED) {
                msg += &format!("\n  {v}");
            }
            if self.valid.len() > MAX_LISTED {
                msg += &format!("\n  … and {} more", self.valid.len() - MAX_LISTED);
            }
        }
        Err(Fault::Other(msg))
    }
}

fn hint<'a>(text: &str) -> Refusal<'a> {
    Refusal {
        hint: text.into(),
        ..Refusal::default()
    }
}

fn other<T>(msg: String) -> Result<T> {
    Err(Fault::Other(msg))
}

fn strs(names: &[String]) -> Vec<&str> {
    names.iter().map(String::as_str).collect()
}

/// The hours or minutes at the start of `s`, of at least `min` digits, and the rest.
fn clock(s: &str, min: usize, max: i64) -> Option<(i64, &str)> {
    let len = s.bytes().take(2).take_while(u8::is_ascii_digit).count();
    let n = s[..len].parse().ok().filter(|n| len >= min && *n <= max)?;
    Some((n, &s[len..]))
}

/// The YYYY-MM-DD at the start of `s`, and the rest.
fn day(s: &str) -> Option<(Date, &str)> {
    let (day, rest) = s.split_at_checked(10)?;
    let n = |part: &str| -> Option<i16> {
        let digits = part.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| part.parse().ok())?
    };
    let mut parts = day.split('-');
    let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
    if (y.len(), m.len(), parts.next()) != (4, 2, None) {
        return None;
    }
    let date = Date::new(n(y)?, n(m)?.try_into().ok()?, n(d)?.try_into().ok()?);
    Some((date.ok()?, rest))
}

/// Epoch milliseconds of an RFC 3339 time, as loosely as Go reads one.
fn rfc3339_ms(s: &str) -> Option<i64> {
    let (date, rest) = day(s)?;
    let (h, rest) = clock(rest.strip_prefix('T')?, 1, 23)?;
    let (m, rest) = clock(rest.strip_prefix(':')?, 2, 59)?;
    let (s, mut rest) = clock(rest.strip_prefix(':')?, 2, 59)?;
    let mut ms = 0;
    if let Some(fraction) = rest.strip_prefix(['.', ',']) {
        let len = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if len == 0 {
            return None;
        }
        ms = format!("{:0<3.3}", &fraction[..len]).parse().ok()?;
        rest = &fraction[len..];
    }
    let mut offset = 0;
    if rest != "Z" {
        let sign = match rest.chars().next()? {
            '+' => 1,
            '-' => -1,
            _ => return None,
        };
        let (h, rest) = clock(&rest[1..], 2, 24)?;
        let (m, rest) = clock(rest.strip_prefix(':')?, 2, 60)?;
        if !rest.is_empty() {
            return None;
        }
        offset = sign * (h * 60 + m);
    }
    Some(day_ms(date) + ((h * 60 + m - offset) * 60 + s) * 1000 + ms)
}

/// Epoch milliseconds of an RFC 3339 time, or of 2026-10-07T14:30 in `zone`.
fn date_time_ms(s: &str, zone: &TimeZone) -> Option<i64> {
    if let Some(ms) = rfc3339_ms(s) {
        return Some(ms);
    }
    let (date, rest) = day(s)?;
    let time = match rest.strip_prefix('T') {
        Some(time) => time,
        None => rest.strip_prefix(' ')?.trim_start_matches(' '),
    };
    let (h, rest) = clock(time, 1, 23)?;
    let (m, rest) = clock(rest.strip_prefix(':')?, 2, 59)?;
    if !rest.is_empty() {
        return None;
    }
    let local = day_ms(date) / 1000 + (h * 60 + m) * 60;
    let offset = |at: i64| {
        // The last day of the year 9999 is past jiff's range.
        let at = at.clamp(Timestamp::MIN.as_second(), Timestamp::MAX.as_second());
        let at = Timestamp::from_second(at).ok()?;
        Some(i64::from(zone.to_offset(at).seconds()))
    };
    // Go's choice in the hour a clock change skips or repeats.
    let first = offset(local)?;
    let used = if first == 0 {
        0
    } else {
        offset(local - first)?
    };
    Some((local - used) * 1000)
}

/// The value of a hexadecimal number such as 1.8p3, after its sign and 0x. A digit or "0x" stands
/// before each `_`, and a digit after it.
fn hex_float(s: &str) -> Option<f64> {
    let (digits, power) = s.split_once('p')?;
    let b = digits.as_bytes();
    let hex = |i: usize| b.get(i).is_some_and(u8::is_ascii_hexdigit);
    let (mut value, mut exponent, mut any, mut point) = (0u64, 0i64, false, false);
    for (i, c) in digits.chars().enumerate() {
        match c {
            '.' if !point => point = true,
            '_' if (i == 0 || hex(i - 1)) && hex(i + 1) => {}
            _ => {
                let digit = u64::from(c.to_digit(16)?);
                any = true;
                if value >> 60 == 0 {
                    value = value << 4 | digit;
                    exponent -= if point { 4 } else { 0 };
                } else {
                    // Past what a float holds: it only matters whether something was there.
                    value |= u64::from(digit != 0);
                    exponent += if point { 0 } else { 4 };
                }
            }
        }
    }
    let count = power.strip_prefix(['+', '-']).unwrap_or(power).as_bytes();
    let plain = count.iter().enumerate().all(|(i, c)| {
        let digit = |i: usize| count.get(i).is_some_and(u8::is_ascii_digit);
        c.is_ascii_digit() || *c == b'_' && i > 0 && digit(i - 1) && digit(i + 1)
    });
    if !any || count.is_empty() || !plain {
        return None;
    }
    let far = if power.starts_with('-') {
        -100_000
    } else {
        100_000
    };
    let power = power.replace('_', "").parse().unwrap_or(far);
    let whole = exponent.saturating_add(power).clamp(-100_000, 100_000);
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    Some(libm::ldexp(value as f64, whole as i32))
}

/// Go's strconv.ParseFloat.
fn float(s: &str) -> Option<f64> {
    let word = s.to_ascii_lowercase();
    if word == "nan" {
        return Some(f64::NAN);
    }
    let unsigned = word.strip_prefix(['+', '-']).unwrap_or(&word);
    if matches!(unsigned, "inf" | "infinity") {
        let negative = word.starts_with('-');
        return Some(if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    if let Some(digits) = unsigned.strip_prefix("0x") {
        let n = hex_float(digits).filter(|n| n.is_finite())?;
        return Some(if word.starts_with('-') { -n } else { n });
    }
    let b = word.as_bytes();
    let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let plain = b.iter().enumerate().all(|(i, c)| match c {
        b'0'..=b'9' | b'.' | b'e' | b'+' | b'-' => true,
        b'_' => i > 0 && digit(i - 1) && digit(i + 1),
        _ => false,
    });
    let n = plain.then(|| word.replace('_', "").parse::<f64>().ok())??;
    n.is_finite().then_some(n)
}

/// A duration such as "1w 2d 4h" or 90m as [weeks, days, hours, minutes], with minutes over 59
/// carried into hours.
fn period_units(s: &str) -> Option<[i64; 4]> {
    let mut units = [0i64; 4];
    let (mut n, mut digits, mut any) = (0i64, false, false);
    for c in s.chars() {
        match c {
            '0'..='9' => {
                n = n.wrapping_mul(10).wrapping_add(i64::from(c as u8 - b'0'));
                digits = true;
            }
            'w' | 'W' | 'd' | 'D' | 'h' | 'H' | 'm' | 'M' if digits => {
                let at = "wdhm".find(c.to_ascii_lowercase())?;
                units[at] = units[at].wrapping_add(n);
                (n, digits, any) = (0, false, true);
            }
            _ => return None,
        }
    }
    if digits || !any {
        return None;
    }
    units[2] = units[2].wrapping_add(units[3] / 60);
    units[3] %= 60;
    Some(units)
}

/// A duration as a command takes it, "1w2d"; None when it is not one.
fn period(s: &str) -> Option<String> {
    let blank = |c: char| c.is_ascii_whitespace();
    let mut after_digit = false;
    let mut out = String::new();
    // Spaces may stand anywhere but between two digits.
    for word in s.split(blank).filter(|w| !w.is_empty()) {
        if after_digit && word.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        after_digit = word.ends_with(|c: char| c.is_ascii_digit());
        out += word;
    }
    period_units(&out).map(|_| out)
}

impl Definition {
    /// How `raw`, the text after "Name=", is written. An empty one clears the field. A field with
    /// several values takes a list separated by commas, which replaces its values.
    pub fn encode(&self, raw: &str, cx: &mut Context) -> Result<Write> {
        let name = quoted(&self.name);
        let field_type = &self.field_type;
        let Some((one, many)) = self.kind.wire_types() else {
            return other(format!(
                "field {name} has type {}, which ytrack cannot set with --field; use `ytrack issue command`",
                quoted(field_type)
            ));
        };
        if self.multi && many.is_empty() {
            return other(format!(
                "field {name} is a multi-value {field_type} field, which ytrack cannot set with --field; use `ytrack issue command`"
            ));
        }
        if self.kind == Kind::Group && self.groups.is_none() {
            return other(format!(
                "YouTrack did not list the groups field {name} accepts, so ytrack does not set it; use `ytrack issue command`"
            ));
        }
        let raw = raw.trim();
        if raw.is_empty() && !self.can_be_empty {
            return other(format!("field {name} cannot be empty in this project"));
        }
        let how = if self.multi {
            let parts = self.split_list(raw)?;
            let items: Result<Vec<Item>> = parts.iter().map(|p| self.item(p, cx)).collect();
            How::Rest(many, Value::Many(items?))
        } else if raw.is_empty() {
            How::Rest(one, Value::Clear)
        } else if self.kind == Kind::Period {
            match period(raw) {
                Some(p) => How::Period(p),
                None => {
                    return hint("expected a duration such as 1w 2d 4h 30m").of(&self.name, raw);
                }
            }
        } else {
            How::Rest(one, Value::One(self.item(raw, cx)?))
        };
        Ok(Write {
            name: self.name.clone(),
            how,
        })
    }

    /// Splits a list on commas; `\,` is a comma inside a value. Neighbours that together name one
    /// value stay one, the longest such run first: values only across a comma followed by a space,
    /// so "A,B" is always two; users across any comma, unless every piece is exactly a login and no
    /// comma is followed by a space.
    fn split_list(&self, s: &str) -> Result<Vec<String>> {
        // Whether each piece's comma is followed by a space.
        let (mut pieces, mut spaced) = (vec![String::new()], vec![]);
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            let last = pieces.len() - 1;
            match c {
                '\\' if chars.peek() == Some(&',') => {
                    chars.next();
                    pieces[last].push(',');
                }
                ',' => {
                    let blank = |c: &char| c.is_ascii_whitespace() || *c == '\u{b}';
                    spaced.push(chars.peek().is_some_and(blank));
                    pieces.push(String::new());
                }
                c => pieces[last].push(c),
            }
        }
        let (mut out, mut i) = (vec![], 0);
        while i < pieces.len() {
            let run = (i + 2..=pieces.len()).rev().find(|j| {
                self.joins(&pieces[i..*j], &spaced[i..*j - 1])
                    && self.names(pieces[i..*j].join(",").trim())
            });
            let end = run.unwrap_or(i + 1);
            let joined = pieces[i..end].join(",");
            let part = joined.trim();
            if run.is_some() {
                self.refuse_logins(part, &pieces[i..end])?;
            }
            if !part.is_empty() {
                out.push(part.to_string());
            }
            i = end;
        }
        Ok(out)
    }

    fn users(&self) -> &[User] {
        self.users.as_deref().unwrap_or_default()
    }

    /// Whether pieces around these commas may be one value.
    fn joins(&self, pieces: &[String], spaced: &[bool]) -> bool {
        if self.kind != Kind::User {
            return spaced.iter().all(|s| *s);
        }
        let login = |p: &String| self.users().iter().any(|u| u.login == p.trim());
        spaced.contains(&true) || !pieces.iter().all(login)
    }

    /// Whether `v` names one value, group or user as a whole. Archived values count, so that they
    /// are refused as archived.
    fn names(&self, v: &str) -> bool {
        let (key, person) = (value_key(v), user_key(v));
        let groups = self.groups.iter().flatten();
        let mut names = self.values.iter().chain(&self.archived).chain(groups);
        let user = |name: &str| !name.is_empty() && user_key(name) == person;
        names.any(|n| !n.is_empty() && value_key(n) == key)
            || self
                .users()
                .iter()
                .any(|u| user(&u.full_name) || user(&u.email))
    }

    /// Refuses a run of pieces that is one user's full name or e-mail when every piece is a login
    /// too: the list could mean either.
    fn refuse_logins(&self, run: &str, pieces: &[String]) -> Result<()> {
        if self.kind != Kind::User {
            return Ok(());
        }
        let users = self.users();
        let named = |u: &&User| {
            user_key(&u.full_name) == user_key(run)
                || !u.email.is_empty() && same_text(&u.email, run)
        };
        let mut suggest: Vec<String> = users
            .iter()
            .filter(named)
            .map(|u| u.login.clone())
            .collect();
        let mut logins = vec![];
        for p in pieces.iter().map(|p| p.trim()) {
            let exact = users.iter().find(|u| u.login == p);
            let Some(u) = exact.or_else(|| users.iter().find(|u| same_text(&u.login, p))) else {
                return Ok(());
            };
            logins.push(u.login.as_str());
            if !suggest.contains(&u.login) {
                suggest.push(u.login.clone());
            }
        }
        Refusal {
            hint: format!(
                r"{} is a full name and also a list of logins; write {} for the logins, or the comma in the name as \,",
                quoted(run),
                logins.join(",")
            ),
            suggest,
            ambiguous: true,
            ..Refusal::default()
        }
        .of(&self.name, run)
    }

    fn item(&self, v: &str, cx: &mut Context) -> Result<Item> {
        let bad = |text: &str| hint(text).of(&self.name, v);
        Ok(match self.kind {
            Kind::Group => {
                let groups = strs(self.groups.as_deref().unwrap_or_default());
                match pick_value(&groups, v) {
                    Pick::One(name, noted) => {
                        if noted {
                            self.note(cx, &name, v);
                        }
                        Item::Name(name)
                    }
                    miss => {
                        let why = "not a group the field accepts";
                        return self.missed(v, "group", miss, why, groups);
                    }
                }
            }
            Kind::Enum | Kind::State | Kind::Version | Kind::Build | Kind::Owned => {
                Item::Name(self.bundle_value(v, cx)?)
            }
            Kind::User => Item::Login(self.user_value(v, cx)?),
            Kind::Date => match day(v) {
                // YouTrack stores dates at midday UTC.
                Some((date, "")) => Item::Int(day_ms(date) + 12 * 3_600_000),
                _ => return bad("expected a date as YYYY-MM-DD"),
            },
            Kind::DateTime => match date_time_ms(v, cx.zone) {
                Some(ms) => Item::Int(ms),
                None => {
                    return bad("expected a date and time as 2026-10-07T14:30 (local) or RFC 3339");
                }
            },
            Kind::Text => Item::Text(v.into()),
            _ => match self.field_type.as_str() {
                "integer" => match v.parse() {
                    Ok(n) => Item::Int(n),
                    Err(_) => return bad("expected a whole number"),
                },
                "float" => match float(v) {
                    Some(n) => Item::Float(n),
                    None => return bad("expected a number"),
                },
                _ => Item::Plain(v.into()),
            },
        })
    }

    fn note(&self, cx: &mut Context, used: &str, typed: &str) {
        let (used, typed, name) = (quoted(used), quoted(typed), quoted(&self.name));
        (cx.note)(&format!("using {used} for {typed} in field {name}"));
    }

    /// The error for a value that matched none or several of `what`.
    fn missed<T>(&self, v: &str, what: &str, miss: Pick, why: &str, valid: Vec<&str>) -> Result<T> {
        let (hint, suggest, ambiguous) = match miss {
            Pick::Many(all) => (
                format!("{} matches more than one {what}", quoted(v)),
                all,
                true,
            ),
            Pick::None(close) => (why.into(), close, false),
            Pick::One(..) => (why.into(), vec![], false),
        };
        Refusal {
            hint,
            valid,
            suggest,
            ambiguous,
        }
        .of(&self.name, v)
    }

    fn bundle_value(&self, v: &str, cx: &mut Context) -> Result<String> {
        if self.values.is_empty() && self.archived.is_empty() {
            if !self.values_read {
                // The bundle was not readable: YouTrack decides.
                return Ok(v.into());
            }
            return hint(&format!(
                "the field has no values yet; add {v} to its bundle in the project settings first"
            ))
            .of(&self.name, v);
        }
        let archived = |n: &String| self.archived.contains(n) && !self.values.contains(n);
        let refuse_archived = || {
            Refusal {
                hint: "it is archived".into(),
                valid: strs(&self.values),
                ..Refusal::default()
            }
            .of(&self.name, v)
        };
        // Archived values take part, so one named whole is refused as archived rather than taken for
        // a prefix of an active one, and a prefix of both is ambiguous.
        let all: Vec<&str> = self
            .values
            .iter()
            .chain(&self.archived)
            .map(String::as_str)
            .collect();
        if let Some((name, alias)) = self.localized_value(&all, v)? {
            if archived(&name) {
                return refuse_archived();
            }
            if alias {
                let (used, typed, field) = (quoted(&name), quoted(v), quoted(&self.name));
                (cx.note)(&format!(
                    "using {used} for {typed} in field {field} (its name in the instance's language)"
                ));
            }
            return Ok(name);
        }
        match pick_value(&all, v) {
            Pick::One(name, _) if archived(&name) => refuse_archived(),
            Pick::One(name, noted) => {
                if noted {
                    self.note(cx, &name, v);
                }
                Ok(name)
            }
            Pick::Many(suggest) => {
                let mut hint = format!("{} matches more than one value", quoted(v));
                let old: Vec<String> = suggest
                    .iter()
                    .filter(|n| archived(n))
                    .map(|n| quoted(n))
                    .collect();
                match &old[..] {
                    [] => {}
                    [one] => hint += &format!(" ({one} is archived)"),
                    [first @ .., last] => {
                        hint += &format!(" ({} and {last} are archived)", first.join(", "));
                    }
                }
                Refusal {
                    hint,
                    suggest,
                    ambiguous: true,
                    ..Refusal::default()
                }
                .of(&self.name, v)
            }
            Pick::None(mut close) => {
                close.retain(|n| !archived(n));
                self.missed(v, "value", Pick::None(close), "", strs(&self.values))
            }
        }
    }

    /// Matches the names and the localized names exactly, then ignoring case; gives the name and
    /// whether the localized one matched. A text that is one value's name and another's localized
    /// name is an error.
    fn localized_value(&self, all: &[&str], v: &str) -> Result<Option<(String, bool)>> {
        let steps: [fn(&str, &str) -> bool; 2] = [|a, b| a == b, same_text];
        for same in steps {
            let (mut found, mut how, mut alias) = (vec![], vec![], false);
            for n in all {
                // The last one counts when a name is there twice.
                let local = self.localized.iter().rev().find(|(name, _)| name == n);
                if same(n, v) {
                    how.push(quoted(n));
                } else if let Some((_, l)) = local.filter(|(_, l)| same(l, v)) {
                    how.push(format!("{} (shown as {})", quoted(n), quoted(l)));
                    alias = true;
                } else {
                    continue;
                }
                found.push(n.to_string());
            }
            match found.len() {
                0 => {}
                1 => return Ok(found.pop().map(|n| (n, alias))),
                // Left to the name rules, which list them.
                _ if !alias => return Ok(None),
                _ => {
                    return Refusal {
                        hint: format!(
                            "{} names more than one value: {}; ytrack does not guess",
                            quoted(v),
                            how.join(" and ")
                        ),
                        suggest: found,
                        ambiguous: true,
                        ..Refusal::default()
                    }
                    .of(&self.name, v);
                }
            }
        }
        Ok(None)
    }

    fn user_value(&self, v: &str, cx: &mut Context) -> Result<String> {
        if v == "me" {
            return (cx.me)();
        }
        let users = self.users();
        if users.is_empty() {
            return Ok(v.into());
        }
        match pick_user(users, v) {
            Pick::One(login, noted) => {
                if noted {
                    let (used, typed, name) = (quoted(&login), quoted(v), quoted(&self.name));
                    (cx.note)(&format!("using login {used} for {typed} in field {name}"));
                }
                Ok(login)
            }
            miss => {
                let mut valid = vec!["me"];
                valid.extend(users.iter().map(|u| u.login.as_str()));
                let why = "not a login, e-mail or full name the field accepts";
                self.missed(v, "user", miss, why, valid)
            }
        }
    }
}

/// A float as Go's json.Marshal writes it.
fn push_float(out: &mut String, f: f64) -> std::result::Result<(), String> {
    if !f.is_finite() {
        let name = match f {
            f if f.is_nan() => "NaN",
            f if f > 0.0 => "+Inf",
            _ => "-Inf",
        };
        return Err(format!("json: unsupported value: {name}"));
    }
    let size = f.abs();
    if size != 0.0 && !(1e-6..1e21).contains(&size) {
        let text = format!("{f:e}");
        *out += &if size < 1.0 {
            text
        } else {
            text.replace('e', "e+")
        };
    } else {
        *out += &f.to_string();
    }
    Ok(())
}

impl Item {
    fn json(&self, out: &mut String) -> std::result::Result<(), String> {
        let (key, text) = match self {
            Item::Name(s) => ("name", s),
            Item::Login(s) => ("login", s),
            Item::Text(s) => ("text", s),
            Item::Plain(s) => {
                push_str(out, s);
                return Ok(());
            }
            Item::Int(n) => {
                *out += &n.to_string();
                return Ok(());
            }
            Item::Float(f) => return push_float(out, *f),
        };
        *out += &format!("{{\"{key}\":");
        push_str(out, text);
        out.push('}');
        Ok(())
    }

    /// What a written value is compared by.
    fn key(&self, kind: &str) -> String {
        match self {
            Item::Name(s) | Item::Login(s) => lower(s),
            Item::Text(s) | Item::Plain(s) => s.clone(),
            Item::Int(ms) if kind == "date" => rfc3339(*ms)[..10].into(),
            Item::Int(ms) if kind == "datetime" => ms.to_string(),
            Item::Int(n) => (*n as f64).to_string(),
            Item::Float(f) => f.to_string(),
        }
    }
}

/// What a value read back is compared by.
fn read_key(v: &Read, kind: &str) -> String {
    match v {
        Read::Named(s) if kind != "text" => lower(s),
        Read::Person(u) => lower(u.login.as_deref().unwrap_or_default()),
        Read::Moment(ms) => ms.to_string(),
        Read::Scalar(raw) => match raw.parse::<f64>() {
            Ok(f) if f.is_finite() => f.to_string(),
            _ => v.text(),
        },
        v => v.text(),
    }
}

/// The minutes in a working day and the working days in a week.
#[derive(Clone, Copy, Default)]
pub struct Schedule {
    pub minutes_a_day: i64,
    pub days_a_week: i64,
}

impl Write {
    /// Appends the IssueCustomField of a REST write.
    pub fn json(&self, out: &mut String) -> std::result::Result<(), String> {
        let How::Rest(wire, value) = &self.how else {
            return Ok(());
        };
        *out += &format!("{{\"$type\":\"{wire}\",\"name\":");
        push_str(out, &self.name);
        *out += ",\"value\":";
        match value {
            Value::Clear => *out += "null",
            Value::One(item) => item.json(out)?,
            Value::Many(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.json(out)?;
                }
                out.push(']');
            }
        }
        out.push('}');
        Ok(())
    }

    /// The YouTrack command of a period.
    pub fn command(&self) -> Option<String> {
        match &self.how {
            How::Period(p) => Some(format!("{} {p}", self.name)),
            How::Rest(..) => None,
        }
    }

    /// Whether `f`, read back after the write, holds what was written. A field that cannot be
    /// decoded counts as applied. An empty text reads back as cleared, and a date matches within 14
    /// hours, the most a server moves it when it stores its own midnight. Without a work schedule a
    /// period fails only when it is certain that it was not applied.
    pub fn applied(&self, f: &Field, schedule: Schedule) -> bool {
        if f.kind == "unknown" {
            return true;
        }
        let (kind, value) = match &self.how {
            How::Rest(_, value) => (f.kind, value),
            How::Period(p) => return period_applied(p, f.values.first(), schedule),
        };
        let written = match value {
            Value::Clear => &[],
            Value::One(item) => std::slice::from_ref(item),
            Value::Many(items) => &items[..],
        };
        if let ("date", [Item::Int(ms)], [Read::Date(at)]) = (kind, written, &f.values[..]) {
            return (at - ms).abs() <= 14 * 3_600_000;
        }
        let mut want: Vec<String> = written.iter().map(|i| i.key(kind)).collect();
        let mut got: Vec<String> = f.values.iter().map(|v| read_key(v, kind)).collect();
        for keys in [&mut want, &mut got] {
            keys.retain(|k| !k.is_empty());
            keys.sort();
        }
        want == got
    }
}

fn period_applied(want: &str, got: Option<&Read>, schedule: Schedule) -> bool {
    let Some(Read::Period(minutes, shown)) = got else {
        return false;
    };
    let Some(want) = period_units(want) else {
        return true;
    };
    let [weeks, days, hours, mins] = want;
    let clock = hours.wrapping_mul(60).wrapping_add(mins);
    let Schedule {
        minutes_a_day,
        days_a_week,
    } = schedule;
    if minutes_a_day > 0 && days_a_week > 0 {
        let days = weeks.wrapping_mul(days_a_week).wrapping_add(days);
        return days.wrapping_mul(minutes_a_day).wrapping_add(clock) == *minutes;
    }
    let got = period(shown).and_then(|p| period_units(&p));
    if got == Some(want) {
        return true;
    }
    if weeks == 0 && days == 0 {
        return clock == *minutes;
    }
    if *minutes <= 0 {
        return false;
    }
    match got {
        None => true,
        Some([w, ..]) if w > 0 => true,
        // Less than a day cannot hold a day or more.
        Some([_, 0, ..]) => false,
        // The days shown tell how long a day is.
        Some([_, d, h, m]) => {
            let rest = minutes - h * 60 - m;
            rest <= 0
                || rest % d != 0
                || weeks > 0
                || days.wrapping_mul(rest / d).wrapping_add(clock) == *minutes
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
