//! Points in time as state.yml keeps them: Go's time.Time, with its zone offset.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::output::rfc3339;

/// An instant and the zone offset it was written with, so a time read from state.yml is written
/// back unchanged. The default is Go's zero time, which means "never".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    secs: i64,
    nanos: u32,
    offset: i32,
}

/// 0001-01-01T00:00:00Z.
const ZERO: i64 = -62_135_596_800;

impl Default for Stamp {
    fn default() -> Self {
        Stamp {
            secs: ZERO,
            nanos: 0,
            offset: 0,
        }
    }
}

impl Stamp {
    pub fn now() -> Stamp {
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Stamp {
            nanos: since.subsec_nanos(),
            ..Stamp::unix(since.as_secs() as i64)
        }
        .local()
    }

    pub fn unix(secs: i64) -> Stamp {
        Stamp {
            secs,
            ..Stamp::default()
        }
    }

    pub fn is_zero(&self) -> bool {
        self.secs == ZERO && self.nanos == 0
    }

    pub fn plus(self, d: Duration) -> Stamp {
        Stamp {
            secs: self.secs.saturating_add_unsigned(d.as_secs()),
            ..self
        }
    }

    pub fn after(&self, other: &Stamp) -> bool {
        (self.secs, self.nanos) > (other.secs, other.nanos)
    }

    /// Whether at least `d` went by between `earlier` and self.
    pub fn at_least_since(&self, earlier: &Stamp, d: Duration) -> bool {
        !earlier.plus(d).after(self)
    }

    /// The same instant in the system's time zone.
    pub fn local(self) -> Stamp {
        Stamp {
            offset: local_offset(self.secs),
            ..self
        }
    }

    fn clock(&self) -> String {
        rfc3339(
            self.secs
                .saturating_add(self.offset.into())
                .saturating_mul(1000),
        )
        .trim_end_matches('Z')
        .to_string()
    }

    /// Go's time.DateTime.
    pub fn date_time(&self) -> String {
        self.clock().replace('T', " ")
    }

    /// Hours and minutes, e.g. 15:04.
    pub fn hour_minute(&self) -> String {
        self.clock().chars().skip(11).take(5).collect()
    }

    fn zone(&self) -> String {
        if self.offset == 0 {
            return "Z".into();
        }
        let (sign, mins) = (
            if self.offset < 0 { '-' } else { '+' },
            self.offset.abs() / 60,
        );
        format!("{sign}{:02}:{:02}", mins / 60, mins % 60)
    }

    /// Go's time.RFC3339.
    pub fn rfc3339(&self) -> String {
        self.clock() + &self.zone()
    }

    /// Go's time.RFC3339Nano, as yaml.v3 writes a time.
    pub fn rfc3339_nano(&self) -> String {
        let frac = match self.nanos {
            0 => String::new(),
            n => format!(".{n:09}").trim_end_matches('0').to_string(),
        };
        self.clock() + &frac + &self.zone()
    }

    /// Reads the timestamps yaml.v3 reads: RFC 3339, also with a space or a lowercase t, without a
    /// zone (UTC), or a date alone.
    pub fn parse(s: &str) -> Option<Stamp> {
        let (date, rest) = match s.find(['T', 't', ' ']) {
            Some(i) => (&s[..i], &s[i + 1..]),
            None => (s, "0:0:0Z"),
        };
        let mut d = date.split('-').map(digits);
        let (year, month, day) = (d.next()??, d.next()??, d.next()??);
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            2 => 28 + i64::from(leap),
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        if d.next().is_some() || !(1..=12).contains(&month) || !(1..=days).contains(&day) {
            return None;
        }
        let at = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
        let (time, zone) = rest.split_at(at);
        let offset = match zone.split_at_checked(1) {
            None | Some(("Z" | "z", "")) => 0,
            Some((sign, hm)) => {
                let (h, m) = hm.split_once(':')?;
                let secs = digits(h)? * 3600 + digits(m)? * 60;
                if secs > 86_400 {
                    return None;
                }
                if sign == "-" { -secs } else { secs }
            }
        };
        let (time, frac) = time.split_once('.').unwrap_or((time, "0"));
        let mut t = time.split(':').map(digits);
        let (hour, min, sec) = (t.next()??, t.next()??, t.next()??);
        if t.next().is_some() || hour > 23 || min > 59 || sec > 59 {
            return None;
        }
        digits(&frac[..1.min(frac.len())])?;
        let frac: String = frac.chars().chain("000000000".chars()).take(9).collect();
        Some(Stamp {
            secs: civil_days(year, month, day) * 86_400 + hour * 3600 + min * 60 + sec - offset,
            nanos: digits(&frac)? as u32,
            offset: offset as i32,
        })
    }
}

fn digits(s: &str) -> Option<i64> {
    if s.is_empty() || s.len() > 9 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Days from 1970-01-01 (Howard Hinnant's days_from_civil).
fn civil_days(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// C's struct tm. Only its first six fields are read; the padding covers the ones some platforms
/// add at the end.
#[repr(C)]
#[derive(Default)]
struct Tm {
    sec: i32,
    min: i32,
    hour: i32,
    mday: i32,
    mon: i32,
    year: i32,
    rest: [i32; 3],
    extra: [u64; 6],
}

// The standard library has no time zones, and links the C library that does.
#[cfg(unix)]
unsafe extern "C" {
    fn localtime_r(time: *const i64, tm: *mut Tm) -> *mut Tm;
}

#[cfg(windows)]
unsafe extern "C" {
    fn _localtime64_s(tm: *mut Tm, time: *const i64) -> i32;
}

/// Seconds east of UTC in the system's zone at an instant; 0 when the C library cannot tell.
fn local_offset(secs: i64) -> i32 {
    let mut tm = Tm::default();
    // SAFETY: both pointers are valid for the call, and Tm is at least as large as struct tm on
    // every platform ytrack ships for (all 64-bit, so time_t is 64 bits).
    #[cfg(unix)]
    let ok = !unsafe { localtime_r(&secs, &mut tm) }.is_null();
    #[cfg(windows)]
    let ok = unsafe { _localtime64_s(&mut tm, &secs) } == 0;
    if !ok {
        return 0;
    }
    let days = civil_days(
        i64::from(tm.year) + 1900,
        i64::from(tm.mon) + 1,
        tm.mday.into(),
    );
    let local =
        days * 86_400 + i64::from(tm.hour) * 3600 + i64::from(tm.min) * 60 + i64::from(tm.sec);
    (local - secs) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_time_go_wrote_it_writes_it_back_unchanged() {
        for s in [
            "0001-01-01T00:00:00Z",
            "2026-12-24T10:11:12.123456789-03:00",
            "2026-12-24T10:11:12.5+05:30",
            "2024-02-29T23:59:59Z",
        ] {
            assert_eq!(Stamp::parse(s).map(|t| t.rfc3339_nano()), Some(s.into()));
        }
        assert_eq!(Stamp::parse("0001-01-01T00:00:00Z"), Some(Stamp::default()));
    }

    #[test]
    fn given_two_zones_it_compares_instants() {
        let a = Stamp::parse("2026-12-24T10:00:00-03:00").unwrap();
        let b = Stamp::parse("2026-12-24T13:00:00Z").unwrap();
        assert!(!a.after(&b) && !b.after(&a));
        assert_eq!(b, Stamp::unix(1_798_117_200));
    }

    #[test]
    fn given_text_that_is_no_time_it_refuses_it() {
        for s in [
            "",
            "soon",
            "2026-13-01T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2026-12-24T25:00:00Z",
            "2026-12-24T10:00:00+3",
            "2026-12-24T10:00:00.Z",
        ] {
            assert_eq!(Stamp::parse(s), None, "{s}");
        }
    }
}
