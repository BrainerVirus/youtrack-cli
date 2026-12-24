//! JSON values as gojq holds them, how it compares and shows them, and its errors.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

use super::big::Big;
use super::json::{Escape, quote};

pub type Array = Rc<Vec<Val>>;
pub type Object = Rc<BTreeMap<Rc<str>, Val>>;

/// A JSON value as gojq holds it: documents have floats, queries also make integers.
#[derive(Clone, Debug, Default)]
pub enum Val {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    /// An integer that left the 64-bit range.
    Long(Rc<Big>),
    Float(f64),
    /// A number from fromjson, printed as it was written.
    Lit(Rc<str>),
    Str(Rc<str>),
    Arr(Array),
    Obj(Object),
    /// Marks what delpaths removes.
    Gone,
}

use Val::{Arr, Bool, Float, Gone, Int, Lit, Long, Null, Obj, Str};

impl From<&str> for Val {
    fn from(s: &str) -> Val {
        Str(s.into())
    }
}

impl From<String> for Val {
    fn from(s: String) -> Val {
        Str(s.into())
    }
}

pub fn arr(v: Vec<Val>) -> Val {
    Arr(Rc::new(v))
}

pub fn int(n: usize) -> Val {
    Int(n as i64)
}

pub fn obj<const N: usize>(entries: [(&str, Val); N]) -> Val {
    Obj(Rc::new(
        entries.into_iter().map(|(k, v)| (k.into(), v)).collect(),
    ))
}

// Go strings hold any bytes, and @base64d makes some that are not UTF-8. A byte that is not part of
// valid UTF-8 is kept as a character of the last private-use plane, one each, as Go counts them.
pub const RAW: u32 = 0x10_FE00;

pub fn from_bytes(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len());
    for chunk in b.utf8_chunks() {
        out.push_str(chunk.valid());
        out.extend(
            chunk
                .invalid()
                .iter()
                .filter_map(|b| char::from_u32(RAW + u32::from(*b))),
        );
    }
    out
}

pub fn raw_byte(c: char) -> Option<u8> {
    let n = (c as u32).checked_sub(RAW)?;
    (0x80..=0xFF).contains(&n).then_some(n as u8)
}

/// The bytes a string stands for.
pub fn to_bytes(s: &str) -> Vec<u8> {
    if !s.chars().any(|c| raw_byte(c).is_some()) {
        return s.as_bytes().to_vec();
    }
    let mut out = vec![];
    for c in s.chars() {
        match raw_byte(c) {
            Some(b) => out.push(b),
            None => out.extend(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out
}

/// The fewest digits that stand for `f`, with an exponent. When two such numbers are equally near,
/// Go takes the one that ends in an even digit, and Rust the higher one.
pub fn shortest(f: f64) -> String {
    let text = format!("{f:e}");
    let digits = text.split('e').next().unwrap_or_default();
    let count = digits.bytes().filter(u8::is_ascii_digit).count();
    let near = format!("{f:.*e}", count.saturating_sub(1));
    if near.parse() == Ok(f) { near } else { text }
}

/// `shortest` without an exponent.
pub fn decimal(f: f64) -> String {
    let (text, near) = (format!("{f:e}"), shortest(f));
    if text == near {
        return f.to_string();
    }
    // They differ in the last digit only.
    let last = near.split('e').next().and_then(|d| d.chars().last());
    let whole = f.to_string();
    let zeros = whole.len() - whole.trim_end_matches('0').len();
    let zeros = if whole.contains('.') { 0 } else { zeros };
    let end = whole.len() - zeros;
    let digit = last.unwrap_or('0');
    format!("{}{digit}{}", &whole[..end - 1], &whole[end..])
}

/// A number as encoding/json and gojq print it.
pub fn float_text(f: f64) -> String {
    let size = f.abs();
    if size != 0.0 && !(1e-6..1e21).contains(&size) {
        let text = shortest(f);
        return if text.contains("e-") {
            text
        } else {
            text.replace('e', "e+")
        };
    }
    decimal(f)
}

impl Val {
    /// gojq's own encoding, which errors and tostring use; stops soon after `limit` bytes.
    pub fn write(&self, out: &mut String, limit: usize) {
        if out.len() >= limit {
            return;
        }
        match self {
            Null | Gone => out.push_str("null"),
            Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Int(n) => out.push_str(&n.to_string()),
            Long(n) => out.push_str(&n.to_string()),
            Float(f) if f.is_nan() => out.push_str("null"),
            Float(f) => out.push_str(&float_text(f.clamp(f64::MIN, f64::MAX))),
            Lit(n) => out.push_str(n),
            Str(s) if s.len() > limit => {
                let cut = s.char_indices().nth(limit).map_or(s.len(), |(i, _)| i);
                quote(out, &s[..cut], Escape::Jq);
            }
            Str(s) => quote(out, s, Escape::Jq),
            Arr(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if out.len() >= limit {
                        return;
                    }
                    v.write(out, limit);
                }
                out.push(']');
            }
            Obj(m) => {
                out.push('{');
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if out.len() >= limit {
                        return;
                    }
                    quote(out, k, Escape::Jq);
                    out.push(':');
                    v.write(out, limit);
                }
                out.push('}');
            }
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, usize::MAX);
        out
    }

    /// tostring: a string as it is, anything else as JSON.
    pub fn string(&self) -> Rc<str> {
        match self {
            Str(s) => s.clone(),
            v => v.text().into(),
        }
    }

    /// The first 30 bytes of the encoding, as gojq's errors show a value.
    pub fn preview(&self) -> String {
        let mut text = String::new();
        self.write(&mut text, 32);
        let mut bytes = text.into_bytes();
        bytes.truncate(32);
        if bytes.len() > 30 {
            let tail = match self {
                Str(_) => " ...\"",
                Arr(_) => " ...]",
                Obj(_) => " ...}",
                _ => " ...",
            };
            while bytes.len() > 30 - tail.len() {
                // Drops the last character, or one byte of a cut one.
                let whole = (1..=4.min(bytes.len())).find(|n| {
                    let end = &bytes[bytes.len() - n..];
                    std::str::from_utf8(end).is_ok_and(|s| s.chars().count() == 1)
                });
                bytes.truncate(bytes.len() - whole.unwrap_or(1));
            }
            bytes.extend(tail.as_bytes());
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Null | Gone => "null",
            Bool(_) => "boolean",
            Int(_) | Long(_) | Float(_) | Lit(_) => "number",
            Str(_) => "string",
            Arr(_) => "array",
            Obj(_) => "object",
        }
    }

    pub fn typed(&self) -> String {
        match self {
            Null => "null".into(),
            v => format!("{} ({})", v.kind(), v.preview()),
        }
    }

    pub fn truthy(&self) -> bool {
        !matches!(self, Null | Bool(false))
    }

    pub fn num(&self) -> Option<Num> {
        match self {
            Int(n) => Some(Num::I(*n)),
            Long(n) => Some(Num::B(n.clone())),
            Float(f) => Some(Num::F(*f)),
            Lit(s) => parse_number(s).num(),
            _ => None,
        }
    }

    pub fn float(&self) -> Option<f64> {
        Some(self.num()?.float())
    }

    /// Truncated toward zero and clamped, as gojq's ToInt.
    pub fn int(&self) -> Option<i64> {
        Some(match self.num()? {
            Num::I(n) => n,
            Num::B(n) if n.is_negative() => i64::MIN,
            Num::B(_) => i64::MAX,
            Num::F(f) if f.is_nan() => i64::MIN,
            Num::F(f) => f as i64,
        })
    }

    pub fn rank(&self) -> u8 {
        match self {
            Null | Gone => 0,
            Bool(false) => 1,
            Bool(true) => 2,
            Int(_) | Long(_) | Float(_) | Lit(_) => 3,
            Str(_) => 4,
            Arr(_) => 5,
            Obj(_) => 6,
        }
    }
}

#[derive(Clone)]
pub enum Num {
    I(i64),
    B(Rc<Big>),
    F(f64),
}

impl Num {
    pub fn big(&self) -> Big {
        match self {
            Num::I(n) => Big::from(*n),
            Num::B(n) => (**n).clone(),
            Num::F(f) => Big::from(*f as i64),
        }
    }

    pub fn float(&self) -> f64 {
        match self {
            Num::I(n) => *n as f64,
            Num::B(n) => n.to_string().parse().unwrap_or(f64::NAN),
            Num::F(f) => *f,
        }
    }
}

/// Runs `small` on two integers, `large` when that overflows or one has left 64 bits, and `floats`
/// when either is a float.
pub fn arith(
    a: &Num,
    b: &Num,
    small: fn(i64, i64) -> Option<i64>,
    large: fn(&Big, &Big) -> Big,
    floats: fn(f64, f64) -> f64,
) -> Val {
    match (a, b) {
        (Num::F(_), _) | (_, Num::F(_)) => Float(floats(a.float(), b.float())),
        (Num::I(x), Num::I(y)) if let Some(n) = small(*x, *y) => Int(n),
        _ => whole(large(&a.big(), &b.big())),
    }
}

/// An integer in its shortest form.
pub fn whole(n: Big) -> Val {
    match n.to_string().parse() {
        Ok(n) => Int(n),
        Err(_) => Long(Rc::new(n)),
    }
}

pub fn parse_number(s: &str) -> Val {
    if let Ok(n) = s.parse::<i64>() {
        return Int(n);
    }
    if s.contains(['.', 'e', 'E'])
        && let Ok(f) = s.parse::<f64>()
    {
        return Float(f);
    }
    Big::parse(s).map_or(Float(f64::NAN), whole)
}

pub fn negate(v: &Val) -> Option<Val> {
    Some(match v {
        Lit(s) => Lit(s
            .strip_prefix('-')
            .map_or_else(|| format!("-{s}"), String::from)
            .into()),
        v => match v.num()? {
            Num::F(f) => Float(-f),
            n => whole(n.big().negated()),
        },
    })
}

pub fn less(a: f64, b: f64) -> bool {
    a < b || a.is_nan()
}

pub fn compare(a: &Val, b: &Val) -> Ordering {
    match (a, b) {
        (Str(a), Str(b)) => a.cmp(b),
        (Arr(a), Arr(b)) => a
            .iter()
            .zip(b.iter())
            .map(|(a, b)| compare(a, b))
            .find(|o| o.is_ne())
            .unwrap_or(a.len().cmp(&b.len())),
        (Obj(a), Obj(b)) => a.keys().cmp(b.keys()).then_with(|| {
            a.values()
                .zip(b.values())
                .map(|(a, b)| compare(a, b))
                .find(|o| o.is_ne())
                .unwrap_or(Ordering::Equal)
        }),
        _ => match (a.num(), b.num()) {
            (Some(a @ Num::F(_)), Some(b)) | (Some(a), Some(b @ Num::F(_))) => {
                let (a, b) = (a.float(), b.float());
                if less(a, b) {
                    Ordering::Less
                } else if a == b {
                    Ordering::Equal
                } else {
                    Ordering::Greater
                }
            }
            (Some(Num::I(a)), Some(Num::I(b))) => a.cmp(&b),
            (Some(a), Some(b)) => a.big().cmp(&b.big()),
            _ => a.rank().cmp(&b.rank()),
        },
    }
}

pub fn same(a: &Val, b: &Val) -> bool {
    compare(a, b).is_eq()
}

/// What a failed function throws: a message, or the value given to error().
#[derive(Clone, Debug)]
pub enum Thrown {
    Msg(String),
    Value(Val),
}

pub type Answer = std::result::Result<Val, Thrown>;

pub fn throw<T>(msg: impl Into<String>) -> std::result::Result<T, Thrown> {
    Err(Thrown::Msg(msg.into()))
}

impl Thrown {
    pub fn message(&self) -> String {
        match self {
            Thrown::Msg(m) => m.clone(),
            Thrown::Value(v) => format!("error: {}", v.string()),
        }
    }
}

/// `name` does not take the value `v`.
pub fn refuse<T>(name: &str, v: &Val) -> std::result::Result<T, Thrown> {
    throw(format!("{name} cannot be applied to: {}", v.typed()))
}

pub fn refuse1<T>(name: &str, v: &Val, x: &Val) -> std::result::Result<T, Thrown> {
    refuse(&format!("{name}({})", x.preview()), v)
}

pub fn failed<T>(call: &str, v: &Val, why: &str) -> std::result::Result<T, Thrown> {
    throw(format!(
        "{call} cannot be applied to {}: {why}",
        v.preview()
    ))
}
