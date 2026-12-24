//! --jq: filters JSON as gh does with gojq v0.12.20.
//!
//! This is a port of gojq (Copyright (c) 2019-2026 itchyny, MIT; see NOTICE), not a use of the jaq
//! crates: jaq keeps object keys in insertion order, formats numbers its own way and words every
//! error differently, so each result would need translating. Queries are parsed into a tree and run
//! by callbacks: `eval` calls `out` once per result, which gives gojq's backtracking order.
//! jaq is used where a library is needed: the time zone database and rare math functions.

use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::fault::{Fault, Result, quoted};
use crate::output::Io;

pub type Array = Rc<Vec<Val>>;
pub type Object = Rc<BTreeMap<Rc<str>, Val>>;

/// A JSON value as gojq holds it: documents have floats, queries also make integers.
#[derive(Clone, Debug, Default)]
pub enum Val {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    /// An integer that left the 64-bit range. gojq has no limit; this has 128 bits.
    Big(i128),
    Float(f64),
    /// A number from fromjson, printed as it was written.
    Lit(Rc<str>),
    Str(Rc<str>),
    Arr(Array),
    Obj(Object),
    /// Marks what delpaths removes.
    Gone,
}

use Val::{Arr, Big, Bool, Float, Gone, Int, Lit, Null, Obj, Str};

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

fn arr(v: Vec<Val>) -> Val {
    Arr(Rc::new(v))
}

fn int(n: usize) -> Val {
    Int(n as i64)
}

fn obj<const N: usize>(entries: [(&str, Val); N]) -> Val {
    Obj(Rc::new(
        entries.into_iter().map(|(k, v)| (k.into(), v)).collect(),
    ))
}

// Go strings hold any bytes, and @base64d makes some that are not UTF-8. A byte that is not part of
// valid UTF-8 is kept as a character of the last private-use plane, one each, as Go counts them.
const RAW: u32 = 0x10_FF00;

fn from_bytes(b: &[u8]) -> String {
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

fn raw_byte(c: char) -> Option<u8> {
    let n = (c as u32).checked_sub(RAW)?;
    (0x80..=0xFF).contains(&n).then_some(n as u8)
}

/// The bytes a string stands for.
pub fn to_bytes(s: &str) -> Vec<u8> {
    if !s.contains('\u{10FF80}') && !s.chars().any(|c| raw_byte(c).is_some()) {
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

/// A parsed JSON document that keeps the order of keys and the text of numbers.
pub enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

/// Reads JSON with the error messages of Go's encoding/json.
pub struct Reader<'a> {
    text: &'a [u8],
    at: usize,
}

const END: &str = "unexpected end of JSON input";

impl<'a> Reader<'a> {
    pub fn new(text: &'a [u8]) -> Reader<'a> {
        Reader { text, at: 0 }
    }

    /// How much has been read.
    pub fn offset(&self) -> usize {
        self.at
    }

    /// The whole text as one document.
    pub fn document(text: &'a [u8]) -> std::result::Result<Json, String> {
        let mut r = Reader::new(text);
        let v = r.value(0)?;
        match r.peek() {
            None => Ok(v),
            Some(c) => r.bad(c, "after top-level value"),
        }
    }

    /// The next non-blank byte, not consumed.
    pub fn peek(&mut self) -> Option<u8> {
        while let Some(b' ' | b'\t' | b'\r' | b'\n') = self.text.get(self.at) {
            self.at += 1;
        }
        self.text.get(self.at).copied()
    }

    fn bad<T>(&self, c: u8, context: &str) -> std::result::Result<T, String> {
        let shown = match c {
            b'\'' => r"'\''".into(),
            b'"' => "'\"'".into(),
            c if c < 0x80 => format!("'{}'", quoted(&(c as char).to_string()).trim_matches('"')),
            c => format!("'{}'", c as char),
        };
        Err(format!("invalid character {shown} {context}"))
    }

    fn next(&mut self) -> std::result::Result<u8, String> {
        let c = self.text.get(self.at).copied().ok_or(END)?;
        self.at += 1;
        Ok(c)
    }

    pub fn value(&mut self, depth: usize) -> std::result::Result<Json, String> {
        if depth > 10_000 {
            return Err("exceeded max depth".into());
        }
        let c = self.peek().ok_or(END)?;
        match c {
            b'{' => {
                self.at += 1;
                let mut entries = vec![];
                if self.peek().ok_or(END)? == b'}' {
                    self.at += 1;
                    return Ok(Json::Obj(entries));
                }
                loop {
                    let c = self.peek().ok_or(END)?;
                    if c != b'"' {
                        return self.bad(c, "looking for beginning of object key string");
                    }
                    let key = self.string()?;
                    let c = self.peek().ok_or(END)?;
                    if c != b':' {
                        return self.bad(c, "after object key");
                    }
                    self.at += 1;
                    entries.push((key, self.value(depth + 1)?));
                    let c = self.peek().ok_or(END)?;
                    self.at += 1;
                    match c {
                        b',' => {}
                        b'}' => return Ok(Json::Obj(entries)),
                        c => return self.bad(c, "after object key:value pair"),
                    }
                }
            }
            b'[' => {
                self.at += 1;
                let mut items = vec![];
                if self.peek().ok_or(END)? == b']' {
                    self.at += 1;
                    return Ok(Json::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    let c = self.peek().ok_or(END)?;
                    self.at += 1;
                    match c {
                        b',' => {}
                        b']' => return Ok(Json::Arr(items)),
                        c => return self.bad(c, "after array element"),
                    }
                }
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b'-' | b'0'..=b'9' => self.number(),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'n' => self.literal("null", Json::Null),
            c => self.bad(c, "looking for beginning of value"),
        }
    }

    fn literal(&mut self, word: &str, v: Json) -> std::result::Result<Json, String> {
        self.at += 1;
        for want in word.bytes().skip(1) {
            let c = self.next()?;
            if c != want {
                let context = format!("in literal {word} (expecting '{}')", want as char);
                return self.bad(c, &context);
            }
        }
        Ok(v)
    }

    fn digits(&mut self) {
        while self.text.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
    }

    fn number(&mut self) -> std::result::Result<Json, String> {
        let start = self.at;
        if self.text[self.at] == b'-' {
            self.at += 1;
        }
        match self.next()? {
            b'0' => {}
            b'1'..=b'9' => self.digits(),
            c => return self.bad(c, "in numeric literal"),
        }
        if self.text.get(self.at) == Some(&b'.') {
            self.at += 1;
            let c = self.next()?;
            if !c.is_ascii_digit() {
                return self.bad(c, "after decimal point in numeric literal");
            }
            self.digits();
        }
        if let Some(b'e' | b'E') = self.text.get(self.at) {
            self.at += 1;
            let mut c = self.next()?;
            if c == b'+' || c == b'-' {
                c = self.next()?;
            }
            if !c.is_ascii_digit() {
                return self.bad(c, "in exponent of numeric literal");
            }
            self.digits();
        }
        let text = String::from_utf8_lossy(&self.text[start..self.at]);
        Ok(Json::Num(text.into_owned()))
    }

    fn hex4(&mut self) -> std::result::Result<u32, String> {
        let mut n = 0;
        for _ in 0..4 {
            let c = self.next()?;
            match (c as char).to_digit(16) {
                Some(d) => n = n * 16 + d,
                None => return self.bad(c, r"in \u hexadecimal character escape"),
            }
        }
        Ok(n)
    }

    fn string(&mut self) -> std::result::Result<String, String> {
        self.at += 1;
        let mut out: Vec<u8> = vec![];
        let push = |out: &mut Vec<u8>, c: u32| {
            let c = char::from_u32(c).unwrap_or('\u{FFFD}');
            out.extend(c.encode_utf8(&mut [0; 4]).as_bytes());
        };
        loop {
            match self.next()? {
                b'"' => return Ok(String::from_utf8_lossy(&out).into_owned()),
                b'\\' => match self.next()? {
                    c @ (b'"' | b'\\' | b'/') => out.push(c),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'u' => {
                        let high = self.hex4()?;
                        let pair = self.text.get(self.at..self.at + 2) == Some(br"\u");
                        if (0xD800..0xDC00).contains(&high) && pair {
                            let back = self.at;
                            self.at += 2;
                            let low = self.hex4()?;
                            if (0xDC00..0xE000).contains(&low) {
                                let c = 0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                                push(&mut out, c);
                                continue;
                            }
                            self.at = back;
                        }
                        push(&mut out, high);
                    }
                    c => return self.bad(c, "in string escape code"),
                },
                c if c < 0x20 => return self.bad(c, "in string literal"),
                c => out.push(c),
            }
        }
    }
}

impl Json {
    /// As Go's json.Unmarshal gives it: every number a float.
    pub fn decode(self) -> std::result::Result<Val, String> {
        self.build(&|n| match n.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(Float(f)),
            _ => Err(format!(
                "json: cannot unmarshal number {n} into Go value of type float64"
            )),
        })
    }

    fn build(
        self,
        num: &dyn Fn(&str) -> std::result::Result<Val, String>,
    ) -> std::result::Result<Val, String> {
        Ok(match self {
            Json::Null => Null,
            Json::Bool(b) => Bool(b),
            Json::Num(n) => num(&n)?,
            Json::Str(s) => s.into(),
            Json::Arr(items) => arr(items
                .into_iter()
                .map(|v| v.build(num))
                .collect::<std::result::Result<_, _>>()?),
            Json::Obj(entries) => {
                let mut m = BTreeMap::new();
                for (k, v) in entries {
                    m.insert(k.into(), v.build(num)?);
                }
                Obj(Rc::new(m))
            }
        })
    }
}

/// A number as encoding/json and gojq print it.
fn float_text(f: f64) -> String {
    let size = f.abs();
    if size != 0.0 && !(1e-6..1e21).contains(&size) {
        let text = format!("{f:e}");
        return if text.contains("e-") {
            text
        } else {
            text.replace('e', "e+")
        };
    }
    f.to_string()
}

/// How a string is escaped: by Go's json.Marshal, by its encoder without HTML escaping, or by gojq.
#[derive(Clone, Copy, PartialEq)]
pub enum Escape {
    Html,
    Go,
    Jq,
}

pub fn quote(out: &mut String, s: &str, how: Escape) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\u{7f}' if how != Escape::Jq => out.push(c),
            '<' | '>' | '&' if how == Escape::Html => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            '\u{2028}' | '\u{2029}' if how != Escape::Jq => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c if c.is_ascii_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if raw_byte(c).is_some() => out.push_str("\\ufffd"),
            c => out.push(c),
        }
    }
    out.push('"');
}

impl Val {
    /// gojq's own encoding, which errors and tostring use; stops soon after `limit` bytes.
    fn write(&self, out: &mut String, limit: usize) {
        if out.len() >= limit {
            return;
        }
        match self {
            Null | Gone => out.push_str("null"),
            Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Int(n) => out.push_str(&n.to_string()),
            Big(n) => out.push_str(&n.to_string()),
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

    fn text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, usize::MAX);
        out
    }

    /// tostring: a string as it is, anything else as JSON.
    fn string(&self) -> Rc<str> {
        match self {
            Str(s) => s.clone(),
            v => v.text().into(),
        }
    }

    /// The first 30 bytes of the encoding, as gojq's errors show a value.
    fn preview(&self) -> String {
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
            Int(_) | Big(_) | Float(_) | Lit(_) => "number",
            Str(_) => "string",
            Arr(_) => "array",
            Obj(_) => "object",
        }
    }

    fn typed(&self) -> String {
        match self {
            Null => "null".into(),
            v => format!("{} ({})", v.kind(), v.preview()),
        }
    }

    fn truthy(&self) -> bool {
        !matches!(self, Null | Bool(false))
    }

    fn num(&self) -> Option<Num> {
        match self {
            Int(n) => Some(Num::I(*n)),
            Big(n) => Some(Num::B(*n)),
            Float(f) => Some(Num::F(*f)),
            Lit(s) => parse_number(s).num(),
            _ => None,
        }
    }

    fn float(&self) -> Option<f64> {
        Some(match self.num()? {
            Num::I(n) => n as f64,
            Num::B(n) => n as f64,
            Num::F(f) => f,
        })
    }

    /// Truncated toward zero and clamped, as gojq's ToInt.
    fn int(&self) -> Option<i64> {
        Some(match self.num()? {
            Num::I(n) => n,
            Num::B(n) => n.clamp(i64::MIN.into(), i64::MAX.into()) as i64,
            Num::F(f) if f.is_nan() => i64::MIN,
            Num::F(f) => f as i64,
        })
    }

    fn rank(&self) -> u8 {
        match self {
            Null | Gone => 0,
            Bool(false) => 1,
            Bool(true) => 2,
            Int(_) | Big(_) | Float(_) | Lit(_) => 3,
            Str(_) => 4,
            Arr(_) => 5,
            Obj(_) => 6,
        }
    }
}

#[derive(Clone, Copy)]
enum Num {
    I(i64),
    B(i128),
    F(f64),
}

impl Num {
    fn wide(self) -> i128 {
        match self {
            Num::I(n) => n.into(),
            Num::B(n) => n,
            Num::F(f) => f as i128,
        }
    }

    fn float(self) -> f64 {
        match self {
            Num::I(n) => n as f64,
            Num::B(n) => n as f64,
            Num::F(f) => f,
        }
    }
}

/// Runs `ints` on two integers, `floats` when either is a float.
fn arith(
    a: Num,
    b: Num,
    ints: impl Fn(i128, i128) -> Option<i128>,
    floats: impl Fn(f64, f64) -> f64,
) -> Val {
    if let (Num::F(_), _) | (_, Num::F(_)) = (a, b) {
        return Float(floats(a.float(), b.float()));
    }
    match ints(a.wide(), b.wide()) {
        Some(n) => whole(n),
        None => Float(floats(a.float(), b.float())),
    }
}

fn whole(n: i128) -> Val {
    i64::try_from(n).map_or(Big(n), Int)
}

fn parse_number(s: &str) -> Val {
    if let Ok(n) = s.parse::<i64>() {
        return Int(n);
    }
    if s.contains(['.', 'e', 'E'])
        && let Ok(f) = s.parse::<f64>()
    {
        return Float(f);
    }
    match s.parse::<i128>() {
        Ok(n) => Big(n),
        Err(_) => Float(s.parse().unwrap_or(f64::NAN)),
    }
}

fn less(a: f64, b: f64) -> bool {
    a < b || a.is_nan()
}

fn compare(a: &Val, b: &Val) -> Ordering {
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
            (Some(a), Some(b)) => a.wide().cmp(&b.wide()),
            _ => a.rank().cmp(&b.rank()),
        },
    }
}

fn same(a: &Val, b: &Val) -> bool {
    compare(a, b).is_eq()
}

/// What a failed function throws: a message, or the value given to error().
#[derive(Clone, Debug)]
enum Thrown {
    Msg(String),
    Value(Val),
}

type Answer = std::result::Result<Val, Thrown>;

fn throw<T>(msg: impl Into<String>) -> std::result::Result<T, Thrown> {
    Err(Thrown::Msg(msg.into()))
}

impl Thrown {
    fn message(&self) -> String {
        match self {
            Thrown::Msg(m) => m.clone(),
            Thrown::Value(v) => format!("error: {}", v.string()),
        }
    }
}

/// `name` does not take the value `v`.
fn refuse<T>(name: &str, v: &Val) -> std::result::Result<T, Thrown> {
    throw(format!("{name} cannot be applied to: {}", v.typed()))
}

fn refuse1<T>(name: &str, v: &Val, x: &Val) -> std::result::Result<T, Thrown> {
    refuse(&format!("{name}({})", x.preview()), v)
}

fn failed<T>(call: &str, v: &Val, why: &str) -> std::result::Result<T, Thrown> {
    throw(format!(
        "{call} cannot be applied to {}: {why}",
        v.preview()
    ))
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    End,
    /// A punctuation byte, or the first byte of anything else.
    Char(u8),
    /// An operator of more than one byte, or a comparison or update operator.
    Op(&'static str),
    Ident(String),
    ModuleIdent(String),
    Keyword(String),
    Var(String),
    ModuleVar(String),
    Index(String),
    Number(String),
    Format(String),
    Text(String),
    TextStart,
    TextQuery,
    TextEnd,
    Invalid,
    BadEscape,
    Unterminated,
}

const KEYWORDS: &str = " or and module import include def as label break null true false if then elif else end try catch reduce foreach ";

/// The lexer of gojq, with the position and text its parse errors name. `token` keeps its old text
/// for some tokens, as there.
struct Lexer<'a> {
    src: &'a str,
    b: &'a [u8],
    at: usize,
    token: String,
    in_string: bool,
}

fn ident(c: u8, tail: bool) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || (tail && c.is_ascii_digit())
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Lexer<'a> {
        Lexer {
            src,
            b: src.as_bytes(),
            at: 0,
            token: String::new(),
            in_string: false,
        }
    }

    fn peek(&self) -> u8 {
        self.b.get(self.at).copied().unwrap_or(0)
    }

    fn take(&mut self, from: usize) -> String {
        self.token = self.src.get(from..self.at).unwrap_or_default().into();
        self.token.clone()
    }

    /// Skips blanks and comments; None at the end.
    fn skip(&mut self) -> Option<u8> {
        loop {
            let c = *self.b.get(self.at)?;
            self.at += 1;
            match c {
                b'#' => loop {
                    match self.peek() {
                        0 => return None,
                        b'\\' => {
                            self.at += 1;
                            match self.peek() {
                                b'\\' | b'\n' => self.at += 1,
                                b'\r' => {
                                    self.at += 1;
                                    if self.peek() == b'\n' {
                                        self.at += 1;
                                    }
                                }
                                _ => {}
                            }
                        }
                        b'\n' | b'\r' => break,
                        _ => self.at += 1,
                    }
                },
                b' ' | b'\t' | b'\r' | b'\n' => {}
                c => return Some(c),
            }
        }
    }

    fn scan_ident(&mut self) {
        while ident(self.peek(), true) {
            self.at += 1;
        }
    }

    /// Also takes "::name"; says whether it did.
    fn scan_module(&mut self) -> bool {
        self.scan_ident();
        let module = self.b[self.at..].starts_with(b"::")
            && self.b.get(self.at + 2).is_some_and(|c| ident(*c, false));
        if module {
            self.at += 3;
            self.scan_ident();
        }
        module
    }

    /// Whether the number that starts here is well formed.
    fn scan_number(&mut self, mut fraction: bool) -> bool {
        loop {
            match self.peek() {
                b'0'..=b'9' => self.at += 1,
                b'.' => {
                    self.at += 1;
                    if fraction {
                        return false;
                    }
                    fraction = true;
                }
                b'e' | b'E' => {
                    self.at += 1;
                    if matches!(self.peek(), b'-' | b'+') {
                        self.at += 1;
                    }
                    let start = self.at;
                    while self.peek().is_ascii_digit() {
                        self.at += 1;
                    }
                    if ident(self.peek(), false) {
                        self.at += 1;
                        return false;
                    }
                    return self.at > start;
                }
                c if ident(c, false) => {
                    self.at += 1;
                    return false;
                }
                _ => return true,
            }
        }
    }

    fn lex(&mut self) -> Tok {
        if self.at == self.b.len() {
            self.token.clear();
            return Tok::End;
        }
        if self.in_string {
            return self.string(self.at);
        }
        let Some(c) = self.skip() else {
            self.token.clear();
            return Tok::End;
        };
        let start = self.at - 1;
        if ident(c, false) {
            let module = self.scan_module();
            let word = self.take(start);
            return if module {
                Tok::ModuleIdent(word)
            } else if KEYWORDS.contains(&format!(" {word} ")) {
                Tok::Keyword(word)
            } else {
                Tok::Ident(word)
            };
        }
        if c.is_ascii_digit() || (c == b'.' && self.peek().is_ascii_digit()) {
            let good = self.scan_number(c == b'.');
            let text = self.take(start);
            return if good {
                Tok::Number(text)
            } else {
                Tok::Invalid
            };
        }
        let next = self.peek();
        match c {
            b'.' if next == b'.' => return self.op(start, 2, ".."),
            b'.' if ident(next, false) => {
                self.scan_ident();
                return Tok::Index(self.take(start)[1..].into());
            }
            b'$' if ident(next, false) => {
                let module = self.scan_module();
                let name = self.take(start);
                return if module {
                    Tok::ModuleVar(name)
                } else {
                    Tok::Var(name)
                };
            }
            b'@' if ident(next, true) => {
                self.scan_ident();
                return Tok::Format(self.take(start));
            }
            b'"' => return self.string(start),
            _ => {}
        }
        const OPS: [&str; 16] = [
            "//=", "//", "|=", "+=", "-=", "*=", "/=", "%=", "==", "!=", ">=", "<=", "=", ">", "<",
            "",
        ];
        for op in &OPS[..15] {
            if self.b[start..].starts_with(op.as_bytes()) {
                return self.op(start, op.len(), op);
            }
        }
        if c >= 0x80 {
            self.at = start + self.src[start..].chars().next().map_or(1, char::len_utf8);
            self.take(start);
        }
        Tok::Char(c)
    }

    fn op(&mut self, start: usize, len: usize, op: &'static str) -> Tok {
        self.at = start + len;
        self.take(start);
        Tok::Op(op)
    }

    fn string(&mut self, start: usize) -> Tok {
        let mut out = String::new();
        let mut i = self.at;
        while i < self.b.len() {
            match self.b[i] {
                b'\\' => {
                    i += 1;
                    let Some(c) = self.b.get(i) else { break };
                    match c {
                        b'u' => {
                            let unit = |i: usize| -> std::result::Result<u32, usize> {
                                let digit = |j: usize| {
                                    let c = self.b.get(i + j)?;
                                    (*c as char).to_digit(16)
                                };
                                (1..=4)
                                    .try_fold(0, |n, j| digit(j).map(|d| n * 16 + d).ok_or(i + j))
                            };
                            let mut code = match unit(i) {
                                Ok(n) => n,
                                Err(bad) => {
                                    self.at = bad;
                                    self.take(i - 1);
                                    return Tok::BadEscape;
                                }
                            };
                            i += 4;
                            if (0xD800..0xDC00).contains(&code)
                                && self.b.get(i + 1..i + 3) == Some(br"\u")
                                && let Ok(low @ 0xDC00..0xE000) = unit(i + 2)
                            {
                                code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                i += 6;
                            }
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                        b'"' | b'/' | b'\\' => out.push(*c as char),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'(' => {
                            if !self.in_string {
                                self.in_string = true;
                                return Tok::TextStart;
                            }
                            if i == self.at + 1 {
                                self.at += 2;
                                self.in_string = false;
                                return Tok::TextQuery;
                            }
                            self.at = i - 1;
                            self.take(start);
                            return Tok::Text(out);
                        }
                        _ => {
                            self.at = i + 1;
                            self.take(i - 1);
                            return Tok::BadEscape;
                        }
                    }
                    i += 1;
                }
                b'"' => {
                    if self.in_string && i == self.at {
                        self.in_string = false;
                        self.at = i + 1;
                        return Tok::TextEnd;
                    }
                    self.at = if self.in_string { i } else { i + 1 };
                    self.take(start);
                    return Tok::Text(out);
                }
                // The opening quote was consumed by the caller, so this is content.
                _ => {
                    let c = self.src[i..].chars().next().unwrap_or_default();
                    out.push(c);
                    i += c.len_utf8().max(1);
                }
            }
        }
        self.at = self.b.len();
        self.token.clear();
        Tok::Unterminated
    }
}

/// Whether tonumber accepts the text.
fn valid_number(s: &str) -> bool {
    let mut l = Lexer::new(s);
    if matches!(l.peek(), b'+' | b'-') {
        l.at += 1;
    }
    let fraction = l.peek() == b'.';
    if fraction {
        l.at += 1;
    }
    l.peek().is_ascii_digit() && l.scan_number(fraction) && l.at == s.len()
}

#[derive(Clone, Debug, Default)]
struct Query {
    defs: Vec<Def>,
    body: Body,
}

#[derive(Clone, Debug, Default)]
enum Body {
    #[default]
    Missing,
    Term(Box<Term>),
    Op(&'static str, Box<Query>, Box<Query>),
    Bind(Box<Query>, Vec<Pattern>, Box<Query>),
}

#[derive(Clone, Debug)]
struct Def {
    name: String,
    params: Vec<String>,
    body: Query,
}

#[derive(Clone, Debug)]
struct Term {
    kind: Kind,
    suffixes: Vec<Suffix>,
}

#[derive(Clone, Debug)]
enum Kind {
    Identity,
    Recurse,
    Const(Val),
    Index(Index),
    Call(String, Vec<Query>),
    Object(Vec<(Key, Option<Query>)>),
    Array(Option<Query>),
    Number(String),
    /// Negated, or with a plus sign.
    Sign(bool, Box<Term>),
    Format(String, Option<Text>),
    Text(Text),
    If(Vec<(Query, Query)>, Option<Query>),
    Try(Query, Option<Query>),
    Reduce(Query, Vec<Pattern>, Query, Query),
    Foreach(Query, Vec<Pattern>, Query, Query, Option<Query>),
    Label(String, Query),
    Break(String),
    Group(Query),
}

#[derive(Clone, Debug)]
enum Text {
    Plain(String),
    Parts(Vec<Query>),
}

#[derive(Clone, Debug)]
enum Index {
    Name(String),
    Text(Text),
    At(Query),
    Slice(Option<Query>, Option<Query>),
}

#[derive(Clone, Debug)]
enum Suffix {
    Index(Index),
    Iter,
    Optional,
}

#[derive(Clone, Debug)]
enum Key {
    Name(String),
    Text(Text),
    Query(Query),
}

#[derive(Clone, Debug)]
enum Pattern {
    Var(String),
    Array(Vec<Pattern>),
    Object(Vec<(Key, Option<Pattern>)>),
}

fn term(kind: Kind) -> Query {
    Query {
        defs: vec![],
        body: Body::Term(Box::new(Term {
            kind,
            suffixes: vec![],
        })),
    }
}

fn binary(op: &'static str, l: Query, r: Query) -> Query {
    Query {
        defs: vec![],
        body: Body::Op(op, Box::new(l), Box::new(r)),
    }
}

/// A module directive: gojq as gh uses it can load none.
struct Parsed {
    query: Query,
    import: Option<String>,
}

struct SyntaxError {
    /// Just after the token.
    offset: usize,
    token: String,
    msg: String,
}

type Parse<T> = std::result::Result<T, SyntaxError>;

struct Parser<'a> {
    lexer: Lexer<'a>,
    ahead: Option<Tok>,
}

/// Binding strength of a binary operator, and whether it is right-associative or not associative.
fn strength(t: &Tok) -> Option<(u8, char, &'static str)> {
    Some(match t {
        Tok::Op("//") => (1, 'r', "//"),
        Tok::Op(op @ ("=" | "|=" | "+=" | "-=" | "*=" | "/=" | "%=" | "//=")) => (2, 'n', op),
        Tok::Keyword(k) if k == "or" => (3, 'l', "or"),
        Tok::Keyword(k) if k == "and" => (4, 'l', "and"),
        Tok::Op(op @ ("==" | "!=" | ">=" | "<=" | ">" | "<")) => (5, 'n', op),
        Tok::Char(b'+') => (6, 'l', "+"),
        Tok::Char(b'-') => (6, 'l', "-"),
        Tok::Char(b'*') => (7, 'l', "*"),
        Tok::Char(b'/') => (7, 'l', "/"),
        Tok::Char(b'%') => (7, 'l', "%"),
        _ => return None,
    })
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Parser<'a> {
        Parser {
            lexer: Lexer::new(src),
            ahead: None,
        }
    }

    fn peek(&mut self) -> &Tok {
        let lexer = &mut self.lexer;
        self.ahead.get_or_insert_with(|| lexer.lex())
    }

    fn next(&mut self) -> Tok {
        self.peek();
        self.ahead.take().unwrap_or(Tok::End)
    }

    /// The error for the token ahead, which nothing accepts.
    fn unexpected<T>(&mut self) -> Parse<T> {
        let tok = self.peek().clone();
        let mut token = self.lexer.token.clone();
        if let Tok::Char(c @ 0..0x80) = tok {
            token = (c as char).to_string();
        }
        let shown = Val::from(token.as_str()).text();
        let msg = match tok {
            Tok::End => "unexpected EOF".into(),
            Tok::Invalid => format!("invalid token {shown}"),
            Tok::BadEscape => {
                format!("invalid escape sequence \"{token}\" in string literal")
            }
            Tok::Unterminated => "unterminated string literal".into(),
            _ => format!("unexpected token {shown}"),
        };
        Err(SyntaxError {
            offset: self.lexer.at,
            token,
            msg,
        })
    }

    fn is(&mut self, c: u8) -> bool {
        *self.peek() == Tok::Char(c)
    }

    fn accept(&mut self, c: u8) -> bool {
        let yes = self.is(c);
        if yes {
            self.ahead = None;
        }
        yes
    }

    fn expect(&mut self, c: u8) -> Parse<()> {
        if self.accept(c) {
            Ok(())
        } else {
            self.unexpected()
        }
    }

    fn word(&mut self, word: &str) -> bool {
        let yes = matches!(self.peek(), Tok::Keyword(k) if k == word);
        if yes {
            self.ahead = None;
        }
        yes
    }

    fn expect_word(&mut self, word: &str) -> Parse<()> {
        if self.word(word) {
            Ok(())
        } else {
            self.unexpected()
        }
    }

    fn var(&mut self) -> Parse<String> {
        match self.peek().clone() {
            Tok::Var(v) => {
                self.ahead = None;
                Ok(v)
            }
            _ => self.unexpected(),
        }
    }

    fn name_or_var(&mut self) -> Parse<String> {
        match self.peek().clone() {
            Tok::Var(v) | Tok::Ident(v) => {
                self.ahead = None;
                Ok(v)
            }
            _ => self.unexpected(),
        }
    }

    fn plain_text(&mut self) -> Parse<String> {
        match self.peek().clone() {
            Tok::Text(v) => {
                self.ahead = None;
                Ok(v)
            }
            _ => self.unexpected(),
        }
    }

    fn program(mut self) -> Parse<Parsed> {
        if self.word("module") {
            self.constant_object()?;
            self.expect(b';')?;
        }
        let mut import = None;
        loop {
            let path;
            if self.word("import") {
                path = self.plain_text()?;
                self.expect_word("as")?;
                self.name_or_var()?;
            } else if self.word("include") {
                path = self.plain_text()?;
            } else {
                break;
            }
            if self.is(b'{') {
                self.constant_object()?;
            }
            self.expect(b';')?;
            import.get_or_insert(path);
        }
        let mut defs = vec![];
        while self.word("def") {
            defs.push(self.def()?);
        }
        let mut query = Query::default();
        if *self.peek() != Tok::End {
            query = self.query()?;
        }
        if *self.peek() != Tok::End {
            return self.unexpected();
        }
        defs.append(&mut query.defs);
        query.defs = defs;
        Ok(Parsed { query, import })
    }

    fn constant_object(&mut self) -> Parse<()> {
        self.expect(b'{')?;
        while !self.accept(b'}') {
            match self.peek() {
                Tok::Ident(_) | Tok::Keyword(_) | Tok::Text(_) => self.ahead = None,
                _ => return self.unexpected(),
            }
            self.expect(b':')?;
            self.constant()?;
            if !self.is(b'}') {
                self.expect(b',')?;
            }
        }
        Ok(())
    }

    fn constant(&mut self) -> Parse<()> {
        if self.is(b'{') {
            return self.constant_object();
        }
        if self.accept(b'[') {
            if self.accept(b']') {
                return Ok(());
            }
            loop {
                self.constant()?;
                if self.accept(b']') {
                    return Ok(());
                }
                self.expect(b',')?;
            }
        }
        match self.peek() {
            Tok::Number(_) | Tok::Text(_) => {}
            Tok::Keyword(k) if matches!(k.as_str(), "null" | "true" | "false") => {}
            _ => return self.unexpected(),
        }
        self.ahead = None;
        Ok(())
    }

    /// After "def".
    fn def(&mut self) -> Parse<Def> {
        let Tok::Ident(name) = self.peek().clone() else {
            return self.unexpected();
        };
        self.ahead = None;
        let mut params = vec![];
        if self.accept(b'(') {
            loop {
                params.push(self.name_or_var()?);
                if self.accept(b')') {
                    break;
                }
                self.expect(b';')?;
            }
        }
        self.expect(b':')?;
        let body = self.query()?;
        self.expect(b';')?;
        Ok(Def { name, params, body })
    }

    fn query(&mut self) -> Parse<Query> {
        let mut left = self.operand()?;
        while self.accept(b',') {
            left = binary(",", left, self.operand()?);
        }
        if self.accept(b'|') {
            left = binary("|", left, self.query()?);
        }
        Ok(left)
    }

    /// What "," and "|" join. A def, a label or a binding takes everything after it.
    fn operand(&mut self) -> Parse<Query> {
        if self.word("def") {
            let def = self.def()?;
            let mut q = self.query()?;
            q.defs.insert(0, def);
            return Ok(q);
        }
        if self.word("label") {
            let name = self.var()?;
            self.expect(b'|')?;
            return Ok(term(Kind::Label(name, self.query()?)));
        }
        let e = self.expr(0)?;
        if self.word("as") {
            let patterns = self.patterns()?;
            self.expect(b'|')?;
            let body = Body::Bind(Box::new(e), patterns, Box::new(self.query()?));
            return Ok(Query { defs: vec![], body });
        }
        Ok(e)
    }

    fn expr(&mut self, least: u8) -> Parse<Query> {
        let mut left = Query {
            defs: vec![],
            body: Body::Term(Box::new(self.term()?)),
        };
        let mut closed = 0;
        while let Some((level, side, op)) = strength(self.peek()) {
            if level < least {
                break;
            }
            if level == closed {
                return self.unexpected();
            }
            self.ahead = None;
            let right = self.expr(if side == 'r' { level } else { level + 1 })?;
            left = binary(op, left, right);
            closed = if side == 'n' { level } else { 0 };
        }
        Ok(left)
    }

    fn patterns(&mut self) -> Parse<Vec<Pattern>> {
        let mut all = vec![self.pattern()?];
        while self.accept(b'?') {
            if *self.peek() != Tok::Op("//") {
                return self.unexpected();
            }
            self.ahead = None;
            all.push(self.pattern()?);
        }
        Ok(all)
    }

    fn pattern(&mut self) -> Parse<Pattern> {
        if self.accept(b'[') {
            let mut items = vec![self.pattern()?];
            while self.accept(b',') {
                items.push(self.pattern()?);
            }
            self.expect(b']')?;
            return Ok(Pattern::Array(items));
        }
        if self.accept(b'{') {
            let mut entries = vec![];
            loop {
                let key = self.key()?;
                let alone = matches!(&key, Key::Name(n) if n.starts_with('$'));
                if alone && !self.is(b':') {
                    entries.push((key, None));
                } else {
                    self.expect(b':')?;
                    entries.push((key, Some(self.pattern()?)));
                }
                if !self.accept(b',') {
                    break;
                }
            }
            self.expect(b'}')?;
            return Ok(Pattern::Object(entries));
        }
        Ok(Pattern::Var(self.var()?))
    }

    /// The key of an object or of an object pattern.
    fn key(&mut self) -> Parse<Key> {
        if self.accept(b'(') {
            let q = self.query()?;
            self.expect(b')')?;
            return Ok(Key::Query(q));
        }
        if let Some(t) = self.text()? {
            return Ok(Key::Text(t));
        }
        match self.peek().clone() {
            Tok::Ident(n) | Tok::Var(n) | Tok::Keyword(n) => {
                self.ahead = None;
                Ok(Key::Name(n))
            }
            _ => self.unexpected(),
        }
    }

    /// A string literal, if one is next.
    fn text(&mut self) -> Parse<Option<Text>> {
        match self.peek().clone() {
            Tok::Text(s) => {
                self.ahead = None;
                Ok(Some(Text::Plain(s)))
            }
            Tok::TextStart => {
                self.ahead = None;
                let mut parts = vec![];
                loop {
                    match self.peek().clone() {
                        Tok::Text(s) => {
                            self.ahead = None;
                            parts.push(term(Kind::Text(Text::Plain(s))));
                        }
                        Tok::TextQuery => {
                            self.ahead = None;
                            let q = self.query()?;
                            self.expect(b')')?;
                            // Before the next token is read, which is string content again.
                            self.lexer.in_string = true;
                            parts.push(term(Kind::Group(q)));
                        }
                        Tok::TextEnd => {
                            self.ahead = None;
                            return Ok(Some(Text::Parts(parts)));
                        }
                        _ => return self.unexpected(),
                    }
                }
            }
            _ => Ok(None),
        }
    }

    /// After "[" where an index, a slice or an iteration may follow.
    fn suffix(&mut self) -> Parse<Suffix> {
        if self.accept(b']') {
            return Ok(Suffix::Iter);
        }
        if self.accept(b':') {
            let end = self.query()?;
            self.expect(b']')?;
            return Ok(Suffix::Index(Index::Slice(None, Some(end))));
        }
        let start = self.query()?;
        if self.accept(b':') {
            let end = if self.is(b']') {
                None
            } else {
                Some(self.query()?)
            };
            self.expect(b']')?;
            return Ok(Suffix::Index(Index::Slice(Some(start), end)));
        }
        self.expect(b']')?;
        Ok(Suffix::Index(Index::At(start)))
    }

    fn term(&mut self) -> Parse<Term> {
        let mut t = Term {
            kind: Kind::Identity,
            suffixes: vec![],
        };
        let mut plain = false;
        t.kind = match self.peek().clone() {
            Tok::Char(b'.') => {
                self.ahead = None;
                if self.accept(b'[') {
                    match self.suffix()? {
                        Suffix::Index(i) => Kind::Index(i),
                        s => {
                            t.suffixes.push(s);
                            Kind::Identity
                        }
                    }
                } else if let Some(s) = self.text()? {
                    Kind::Index(Index::Text(s))
                } else {
                    Kind::Identity
                }
            }
            Tok::Char(c @ (b'+' | b'-')) => {
                self.ahead = None;
                return Ok(Term {
                    kind: Kind::Sign(c == b'-', Box::new(self.term()?)),
                    suffixes: vec![],
                });
            }
            Tok::Char(b'{') => {
                self.ahead = None;
                Kind::Object(self.object()?)
            }
            Tok::Char(b'[') => {
                self.ahead = None;
                if self.accept(b']') {
                    Kind::Array(None)
                } else {
                    let q = self.query()?;
                    self.expect(b']')?;
                    Kind::Array(Some(q))
                }
            }
            Tok::Char(b'(') => {
                self.ahead = None;
                let q = self.query()?;
                self.expect(b')')?;
                Kind::Group(q)
            }
            Tok::Text(_) | Tok::TextStart => match self.text()? {
                Some(s) => Kind::Text(s),
                None => return self.unexpected(),
            },
            _ => {
                plain = true;
                Kind::Identity
            }
        };
        if plain {
            t.kind = self.plain_term()?;
        }
        loop {
            match self.peek().clone() {
                Tok::Index(name) => {
                    self.ahead = None;
                    t.suffixes.push(Suffix::Index(Index::Name(name)));
                }
                Tok::Char(b'[') => {
                    self.ahead = None;
                    let s = self.suffix()?;
                    t.suffixes.push(s);
                }
                Tok::Char(b'?') => {
                    self.ahead = None;
                    t.suffixes.push(Suffix::Optional);
                }
                Tok::Char(b'.') => {
                    self.ahead = None;
                    let s = if self.accept(b'[') {
                        self.suffix()?
                    } else if let Some(s) = self.text()? {
                        Suffix::Index(Index::Text(s))
                    } else {
                        return self.unexpected();
                    };
                    t.suffixes.push(s);
                }
                _ => return Ok(t),
            }
        }
    }

    /// A term that starts with a word, a number or a format.
    fn plain_term(&mut self) -> Parse<Kind> {
        let tok = self.peek().clone();
        let known = match &tok {
            Tok::Op("..")
            | Tok::Index(_)
            | Tok::Ident(_)
            | Tok::ModuleIdent(_)
            | Tok::Var(_)
            | Tok::ModuleVar(_)
            | Tok::Number(_)
            | Tok::Format(_) => true,
            Tok::Keyword(k) => matches!(
                k.as_str(),
                "null" | "true" | "false" | "if" | "try" | "reduce" | "foreach" | "break"
            ),
            _ => false,
        };
        if !known {
            return self.unexpected();
        }
        self.ahead = None;
        Ok(match tok {
            Tok::Op(_) => Kind::Recurse,
            Tok::Index(name) => Kind::Index(Index::Name(name)),
            Tok::Ident(name) | Tok::ModuleIdent(name) => {
                let mut args = vec![];
                if self.accept(b'(') {
                    loop {
                        args.push(self.query()?);
                        if self.accept(b')') {
                            break;
                        }
                        self.expect(b';')?;
                    }
                }
                Kind::Call(name, args)
            }
            Tok::Var(name) | Tok::ModuleVar(name) => Kind::Call(name, vec![]),
            Tok::Number(n) => Kind::Number(n),
            Tok::Format(name) => Kind::Format(name, self.text()?),
            Tok::Keyword(k) => match k.as_str() {
                "null" => Kind::Const(Null),
                "true" => Kind::Const(Bool(true)),
                "false" => Kind::Const(Bool(false)),
                "break" => Kind::Break(self.var()?),
                "if" => {
                    let mut branches = vec![];
                    loop {
                        let test = self.query()?;
                        self.expect_word("then")?;
                        branches.push((test, self.query()?));
                        if !self.word("elif") {
                            break;
                        }
                    }
                    let other = if self.word("else") {
                        Some(self.query()?)
                    } else {
                        None
                    };
                    self.expect_word("end")?;
                    Kind::If(branches, other)
                }
                "try" => {
                    let body = self.term_query()?;
                    let catch = if self.word("catch") {
                        Some(self.term_query()?)
                    } else {
                        None
                    };
                    Kind::Try(body, catch)
                }
                fold => {
                    let source = self.expr(0)?;
                    self.expect_word("as")?;
                    let patterns = self.patterns()?;
                    self.expect(b'(')?;
                    let start = self.query()?;
                    self.expect(b';')?;
                    let update = self.query()?;
                    let mut extract = None;
                    if fold == "foreach" && self.accept(b';') {
                        extract = Some(self.query()?);
                    }
                    self.expect(b')')?;
                    if fold == "foreach" {
                        Kind::Foreach(source, patterns, start, update, extract)
                    } else {
                        Kind::Reduce(source, patterns, start, update)
                    }
                }
            },
            _ => return self.unexpected(),
        })
    }

    fn term_query(&mut self) -> Parse<Query> {
        Ok(Query {
            defs: vec![],
            body: Body::Term(Box::new(self.term()?)),
        })
    }

    /// After "{".
    fn object(&mut self) -> Parse<Vec<(Key, Option<Query>)>> {
        let mut entries = vec![];
        while !self.accept(b'}') {
            let key = self.key()?;
            let needs_value = matches!(key, Key::Query(_));
            let value = if needs_value || self.is(b':') {
                self.expect(b':')?;
                Some(self.object_value()?)
            } else {
                None
            };
            entries.push((key, value));
            if !self.accept(b',') {
                self.expect(b'}')?;
                break;
            }
        }
        Ok(entries)
    }

    fn object_value(&mut self) -> Parse<Query> {
        let left = self.expr(0)?;
        if self.accept(b'|') {
            return Ok(binary("|", left, self.object_value()?));
        }
        Ok(left)
    }
}

impl Query {
    /// The constant a key query stands for: a number or a plain string.
    fn constant(&self) -> Option<Val> {
        match &self.body {
            Body::Term(t) if t.suffixes.is_empty() => t.kind.constant(),
            _ => None,
        }
    }

    /// The path of an assignment such as .a[0].b = f.
    fn constant_path(&self, path: &mut Vec<Val>) -> bool {
        let Body::Term(t) = &self.body else {
            return false;
        };
        let head = match &t.kind {
            Kind::Index(i) => i.constant().map(|k| path.push(k)).is_some(),
            Kind::Group(q) => q.constant_path(path),
            _ => false,
        };
        head && t.suffixes.iter().all(|s| match s {
            Suffix::Index(i) => i.constant().map(|k| path.push(k)).is_some(),
            _ => false,
        })
    }
}

impl Kind {
    fn constant(&self) -> Option<Val> {
        match self {
            Kind::Number(n) => Some(parse_number(n)),
            Kind::Sign(minus, t) if t.suffixes.is_empty() => match (&t.kind, minus) {
                (Kind::Number(n), true) => negate(&parse_number(n)),
                (Kind::Number(n), false) => Some(parse_number(n)),
                _ => None,
            },
            Kind::Text(Text::Plain(s)) => Some(s.as_str().into()),
            _ => None,
        }
    }
}

impl Index {
    fn constant(&self) -> Option<Val> {
        match self {
            Index::Name(n) => Some(n.as_str().into()),
            Index::Text(Text::Plain(s)) => Some(s.as_str().into()),
            Index::Text(_) => None,
            Index::At(q) => q.constant(),
            Index::Slice(start, end) => {
                let bound = |q: &Option<Query>| q.as_ref().map_or(Some(Null), Query::constant);
                Some(obj([("start", bound(start)?), ("end", bound(end)?)]))
            }
        }
    }
}

/// A resolved query. Names are gone: a binding is found by how many newer ones there are.
enum Ir {
    Id,
    Const(Val),
    Pipe(Code, Code),
    Comma(Code, Code),
    Alt(Code, Code),
    And(Code, Code),
    Or(Code, Code),
    If(Code, Code, Option<Code>),
    Try(Code, Option<Code>),
    /// Runs the query and binds the patterns to each result for what follows.
    Bind(Code, Bindings),
    Reduce(Code, Code, Bindings),
    Foreach(Code, Code, Bindings),
    Label(Code),
    Break(usize),
    Def(Rc<Function>, Code),
    Object(Vec<(Code, Option<Code>)>),
    Array(Code),
    Iter,
    /// .[constant]
    Get(Val),
    Index(Code, Code),
    /// The value, the end and the start.
    Slice(Code, Code, Code),
    Native(&'static str, Vec<Code>),
    Range([Code; 3]),
    Path(Code),
    GetPath(Code),
    Last(Code),
    Assign(Code, Code),
    Modify(Code, Code),
    Var(usize),
    Arg(usize),
    Call(usize, Vec<Code>),
    Builtin(usize, Vec<Code>),
}

type Code = Rc<Ir>;

struct Function {
    params: Vec<String>,
    body: OnceCell<Code>,
}

/// The patterns of a binding, each with the code that runs under it. With several (?//) every
/// variable of all of them is null first.
struct Bindings {
    nulls: usize,
    ways: Vec<Way>,
}

struct Way {
    pattern: Shape,
    body: Code,
    /// The third clause of foreach.
    extract: Option<Code>,
}

enum Shape {
    Var,
    Array(Vec<Shape>),
    /// Key, whether the value itself is bound too, and the pattern for the value.
    Object(Vec<(Code, bool, Option<Shape>)>),
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Var,
    Label,
    /// A closure parameter.
    Arg,
    Function(usize),
}

type Scope = Vec<(String, Sort)>;
type Compiled = std::result::Result<Code, String>;

const BUILTINS: &str = r#"
def map(f): [.[] | f];
def add(f): [f] | add;
def map_values(f): .[] |= f;
def in(xs): . as $x | xs | has($x);
def abs: if . < 0 then -. else . end;
def not: if . then false else true end;
def select(f): if f then . else empty end;
def recurse: recurse(.[]?);
def recurse(f): def r: ., (f | r); r;
def recurse(f; cond): def r: ., (f | select(cond) | r); r;
def to_entries: [keys[] as $k | {key: $k, value: .[$k]}];
def from_entries: map({ (.key // .Key // .name // .Name): if has("value") then .value else .Value end }) | add // {};
def with_entries(f): to_entries | map(f) | from_entries;
def while(cond; update): def _while: if cond then ., (update | _while) else empty end; _while;
def until(cond; next): def _until: if cond then . else next | _until end; _until;
def repeat(f): def _repeat: f, _repeat; _repeat;
def range($end): _range(0; $end; 1);
def range($start; $end): _range($start; $end; 1);
def range($start; $end; $step): _range($start; $end; $step);
def min_by(f): _min_by(map([f]));
def max_by(f): _max_by(map([f]));
def sort_by(f): _sort_by(map([f]));
def group_by(f): _group_by(map([f]));
def unique_by(f): _unique_by(map([f]));
def arrays: select(type == "array");
def objects: select(type == "object");
def iterables: select(type | . == "array" or . == "object");
def booleans: select(type == "boolean");
def numbers: select(type == "number");
def finites: select(isfinite);
def normals: select(isnormal);
def strings: select(type == "string");
def nulls: select(. == null);
def values: select(. != null);
def scalars: select(type | . != "array" and . != "object");
def combinations: if length == 0 then [] else .[0][] as $x | [$x] + (.[1:] | combinations) end;
def combinations(n): [limit(n; repeat(.))] | combinations;
def walk(f): def _walk: if type == "array" then map(_walk) elif type == "object" then map_values(_walk) end | f; _walk;
def first: .[0];
def first(g): label $out | g | ., break $out;
def last: .[-1];
def last(g): _last(g);
def isempty(g): label $out | (g | false, break $out), true;
def all: all(.);
def all(y): all(.[]; y);
def all(g; y): isempty(g | select(y | not));
def any: any(.);
def any(y): any(.[]; y);
def any(g; y): isempty(g | select(y)) | not;
def limit($n; g): if $n > 0 then label $out | foreach g as $item ($n; . - 1; $item, if . <= 0 then break $out else empty end) elif $n == 0 then empty else error("limit doesn't support negative count") end;
def skip($n; g): if $n > 0 then foreach g as $item ($n; . - 1; if . < 0 then $item else empty end) elif $n == 0 then g else error("skip doesn't support negative count") end;
def nth($n): .[$n];
def nth($n; g): if $n >= 0 then first(skip($n; g)) else error("nth doesn't support negative index") end;
def truncate_stream(f): . as $n | null | f | if .[0] | length > $n then .[0] |= .[$n:] else empty end;
def fromstream(f): foreach f as $pv (null; if .e then null end | $pv as [$p, $v] | if $pv | length == 2 then setpath(["v"] + $p; $v) | setpath(["e"]; $p | length == 0) else setpath(["e"]; $p | length == 1) end; if .e then .v else empty end);
def tostream: path(def r: (.[]? | r), .; r) as $p | getpath($p) | reduce path(.[]?) as $q ([$p, .]; [$p + $q]);
def del(f): delpaths([path(f)]);
def paths: path(..) | select(. != []);
def paths(f): path(.. | select(f)) | select(. != []);
def pick(f): . as $v | reduce path(f) as $p (null; setpath($p; $v | getpath($p)));
def fromdateiso8601: strptime("%Y-%m-%dT%H:%M:%S%z") | mktime;
def todateiso8601: strftime("%Y-%m-%dT%H:%M:%SZ");
def fromdate: fromdateiso8601;
def todate: todateiso8601;
def match($re): if $re | type == "array" then match($re[0]; $re[1]) else match($re; null) end;
def match($re; $flags): _match($re; $flags; false)[];
def test($re): if $re | type == "array" then test($re[0]; $re[1]) else test($re; null) end;
def test($re; $flags): _match($re; $flags; true);
def capture($re): if $re | type == "array" then capture($re[0]; $re[1]) else capture($re; null) end;
def capture($re; $flags): match($re; $flags) | .captures | _captures;
def scan($re): scan($re; null);
def scan($re; $flags): match($re; $flags + "g") | if .captures == [] then .string else [.captures[].string] end;
def splits($re; $flags): .[foreach (match($re; $flags + "g"), null) as {$offset, $length} (null; {start: .next, end: $offset, next: $offset + $length})];
def splits($re): splits($re; null);
def split($re; $flags): [splits($re; $flags)];
def sub($re; str): sub($re; str; null);
def sub($re; str; $flags): reduce match($re; $flags) as {$offset, $length, $captures} ({s: ., r: []}; reduce ($captures | _captures | str) as $s (.i = 0; .r[.i] += .s[.next:$offset] + $s | .i += 1) | .next = $offset + $length) | .r[] + .s[.next:] // .s;
def gsub($re; str): sub($re; str; "g");
def gsub($re; str; $flags): sub($re; str; $flags + "g");
def inputs: try repeat(input) catch if . == "break" then empty else error end;
def INDEX(stream; idx_expr): reduce stream as $row ({}; .[$row | idx_expr | tostring] = $row);
def INDEX(idx_expr): INDEX(.[]; idx_expr);
def JOIN($idx; idx_expr): [.[] | [., $idx[idx_expr]]];
def JOIN($idx; stream; idx_expr): stream | [., $idx[idx_expr]];
def JOIN($idx; stream; idx_expr; join_expr): stream | [., $idx[idx_expr]] | join_expr;
def IN(s): any(s == .; .);
def IN(src; s): any(src == s; .);
"#;

/// The functions written in Rust, with a digit for each number of arguments they take. Those that
/// `call` compiles itself are listed too, for the builtins function.
const NATIVES: &str = " empty0 path1 env0 builtins0 input0 modulemeta0 debug1 length0 utf8bytelength0 keys0 has1 add0 toboolean0 tonumber0 tostring0 type0 reverse0 contains1 inside1 indices1 index1 rindex1 startswith1 endswith1 ltrimstr1 rtrimstr1 trimstr1 ltrim0 rtrim0 trim0 explode0 implode0 split1 join1 ascii_downcase0 ascii_upcase0 tojson0 fromjson0 format1 _tohtml0 _touri0 _tourid0 _tocsv0 _totsv0 _tosh0 _tobase640 _tobase64d0 _index2 _slice3 _plus0 _negate0 _add2 _subtract2 _multiply2 _divide2 _modulo2 _alternative2 _equal2 _notequal2 _greater2 _less2 _greatereq2 _lesseq2 flatten0 flatten1 _range3 min0 _min_by1 max0 _max_by1 sort0 _sort_by1 _group_by1 unique0 _unique_by1 sin0 cos0 tan0 asin0 acos0 atan0 sinh0 cosh0 tanh0 asinh0 acosh0 atanh0 floor0 round0 nearbyint0 rint0 ceil0 trunc0 significand0 fabs0 sqrt0 cbrt0 exp0 exp100 exp20 expm10 frexp0 modf0 log0 log100 log1p0 log20 logb0 gamma0 tgamma0 lgamma0 erf0 erfc0 j00 j10 y00 y10 atan22 copysign2 drem2 fdim2 fmax2 fmin2 fmod2 hypot2 jn2 nextafter2 nexttoward2 remainder2 ldexp2 scalb2 scalbln2 yn2 pow2 fma3 infinite0 isfinite0 isinfinite0 nan0 isnan0 isnormal0 setpath2 delpaths1 getpath1 transpose0 bsearch1 gmtime0 localtime0 mktime0 strftime1 strflocaltime1 strptime1 now0 _match3 _captures0 error0 error1 halt0 halt_error0 halt_error1 ";

fn native_name(name: &str, args: usize) -> Option<&'static str> {
    let at = NATIVES.find(&format!(" {name}{args} "))? + 1;
    Some(&NATIVES[at..at + name.len()])
}

fn operator(op: &str) -> &'static str {
    match op.trim_end_matches('=') {
        "+" => "_add",
        "-" => "_subtract",
        "*" => "_multiply",
        "/" => "_divide",
        "%" => "_modulo",
        "//" => "_alternative",
        "" if op == "==" => "_equal",
        "!" => "_notequal",
        ">" if op == ">" => "_greater",
        "<" if op == "<" => "_less",
        ">" => "_greatereq",
        _ => "_lesseq",
    }
}

fn format_function(name: &str) -> Option<&'static str> {
    Some(match name {
        "@text" => "tostring",
        "@json" => "tojson",
        "@html" => "_tohtml",
        "@uri" => "_touri",
        "@urid" => "_tourid",
        "@csv" => "_tocsv",
        "@tsv" => "_totsv",
        "@sh" => "_tosh",
        "@base64" => "_tobase64",
        "@base64d" => "_tobase64d",
        _ => return None,
    })
}

#[derive(Default)]
struct Compiler {
    /// Definitions of BUILTINS by name and number of parameters, parsed when first used.
    known: HashMap<(String, usize), usize>,
    functions: RefCell<Vec<Rc<Function>>>,
}

impl Compiler {
    fn compile(&mut self, q: &Query, scope: &mut Scope) -> Compiled {
        let depth = scope.len();
        let mut defs = vec![];
        for d in &q.defs {
            scope.push((d.name.clone(), Sort::Function(d.params.len())));
            let f = Rc::new(Function {
                params: d.params.clone(),
                body: OnceCell::new(),
            });
            self.compile_body(&f, &d.body, scope)?;
            defs.push(f);
        }
        let mut code = self.compile_plain(&q.body, scope)?;
        scope.truncate(depth);
        for f in defs.into_iter().rev() {
            code = Rc::new(Ir::Def(f, code));
        }
        Ok(code)
    }

    /// Parameters are bound as closures in order, then the $ ones again as values.
    fn compile_body(
        &mut self,
        f: &Function,
        body: &Query,
        scope: &mut Scope,
    ) -> std::result::Result<(), String> {
        let depth = scope.len();
        for p in &f.params {
            scope.push((p.trim_start_matches('$').into(), Sort::Arg));
        }
        for p in f.params.iter().filter(|p| p.starts_with('$')) {
            scope.push((p.clone(), Sort::Var));
        }
        let code = self.compile(body, scope)?;
        scope.truncate(depth);
        let _ = f.body.set(code);
        Ok(())
    }

    fn compile_plain(&mut self, body: &Body, scope: &mut Scope) -> Compiled {
        Ok(Rc::new(match body {
            Body::Missing => return Err("missing query (try \".\")".into()),
            Body::Term(t) => return self.compile_term(t, scope),
            Body::Bind(l, patterns, r) => {
                let l = self.compile(l, scope)?;
                Ir::Bind(l, self.bindings(patterns, r, None, scope)?)
            }
            Body::Op(op, l, r) => match *op {
                "|" => {
                    let l = self.compile(l, scope)?;
                    Ir::Pipe(l, self.compile(r, scope)?)
                }
                "," => {
                    let l = self.compile(l, scope)?;
                    Ir::Comma(l, self.compile(r, scope)?)
                }
                "//" => {
                    let l = self.compile(l, scope)?;
                    Ir::Alt(l, self.compile(r, scope)?)
                }
                "and" => {
                    let l = self.compile(l, scope)?;
                    Ir::And(l, self.compile(r, scope)?)
                }
                "or" => {
                    let l = self.compile(l, scope)?;
                    Ir::Or(l, self.compile(r, scope)?)
                }
                "=" => {
                    let mut path = vec![];
                    let r = self.compile(r, scope)?;
                    if l.constant_path(&mut path) {
                        Ir::Native("setpath", vec![Rc::new(Ir::Const(arr(path))), r])
                    } else {
                        Ir::Assign(self.compile(l, scope)?, r)
                    }
                }
                "|=" => {
                    let r = self.compile(r, scope)?;
                    Ir::Modify(self.compile(l, scope)?, r)
                }
                "==" | "!=" | ">=" | "<=" | ">" | "<" | "+" | "-" | "*" | "/" | "%" => {
                    let r = self.compile(r, scope)?;
                    Ir::Native(operator(op), vec![self.compile(l, scope)?, r])
                }
                update => {
                    let r = self.compile(r, scope)?;
                    scope.push(("$%0".into(), Sort::Var));
                    let l = self.compile(l, scope)?;
                    scope.pop();
                    let f =
                        Ir::Native(operator(update), vec![Rc::new(Ir::Id), Rc::new(Ir::Var(0))]);
                    Ir::Bind(
                        r,
                        Bindings {
                            nulls: 0,
                            ways: vec![Way {
                                pattern: Shape::Var,
                                body: Rc::new(Ir::Modify(l, Rc::new(f))),
                                extract: None,
                            }],
                        },
                    )
                }
            },
        }))
    }

    fn bindings(
        &mut self,
        patterns: &[Pattern],
        body: &Query,
        extract: Option<&Query>,
        scope: &mut Scope,
    ) -> std::result::Result<Bindings, String> {
        let depth = scope.len();
        if patterns.len() > 1 {
            for p in patterns {
                pattern_names(p, depth, scope);
            }
        }
        let nulls = scope.len() - depth;
        let mut ways = vec![];
        for p in patterns {
            let pattern = self.shape(p, scope)?;
            let body = self.compile(body, scope)?;
            let extract = extract.map(|e| self.compile(e, scope)).transpose()?;
            ways.push(Way {
                pattern,
                body,
                extract,
            });
            scope.truncate(depth + nulls);
        }
        scope.truncate(depth);
        Ok(Bindings { nulls, ways })
    }

    fn shape(&mut self, p: &Pattern, scope: &mut Scope) -> std::result::Result<Shape, String> {
        Ok(match p {
            Pattern::Var(name) => {
                scope.push((name.clone(), Sort::Var));
                Shape::Var
            }
            Pattern::Array(items) => Shape::Array(
                items
                    .iter()
                    .map(|p| self.shape(p, scope))
                    .collect::<std::result::Result<_, _>>()?,
            ),
            Pattern::Object(entries) => {
                let mut out = vec![];
                for (key, value) in entries {
                    let mut bound = false;
                    let key = match key {
                        Key::Name(n) => {
                            if n.starts_with('$') {
                                bound = true;
                                scope.push((n.clone(), Sort::Var));
                            }
                            Rc::new(Ir::Const(n.trim_start_matches('$').into()))
                        }
                        Key::Text(t) => self.compile_text(t, None, scope)?,
                        Key::Query(q) => self.compile(q, scope)?,
                    };
                    let value = value.as_ref().map(|p| self.shape(p, scope)).transpose()?;
                    out.push((key, bound, value));
                }
                Shape::Object(out)
            }
        })
    }

    fn compile_term(&mut self, t: &Term, scope: &mut Scope) -> Compiled {
        let Some((last, rest)) = t.suffixes.split_last() else {
            return self.compile_kind(&t.kind, scope);
        };
        let before = Term {
            kind: t.kind.clone(),
            suffixes: rest.to_vec(),
        };
        match last {
            Suffix::Index(i) => self.compile_index(&before, i, scope),
            Suffix::Iter => {
                let l = self.compile_term(&before, scope)?;
                Ok(Rc::new(Ir::Pipe(l, Rc::new(Ir::Iter))))
            }
            Suffix::Optional => {
                // Only the last step may fail: .a.b? still reports an error of .a.
                let own = |kind, suffixes| Term { kind, suffixes };
                let step = match rest.last() {
                    Some(Suffix::Index(i)) => Some(own(Kind::Index(i.clone()), vec![])),
                    Some(Suffix::Iter) => Some(own(Kind::Identity, vec![Suffix::Iter])),
                    _ => None,
                };
                let Some(step) = step else {
                    let body = self.compile_term(&before, scope)?;
                    return Ok(Rc::new(Ir::Try(body, None)));
                };
                let l = own(t.kind.clone(), rest[..rest.len() - 1].to_vec());
                let l = self.compile_term(&l, scope)?;
                let step = self.compile_term(&step, scope)?;
                Ok(Rc::new(Ir::Pipe(l, Rc::new(Ir::Try(step, None)))))
            }
        }
    }

    fn compile_index(&mut self, t: &Term, i: &Index, scope: &mut Scope) -> Compiled {
        if let Some(k) = i.constant() {
            let l = self.compile_term(t, scope)?;
            return Ok(Rc::new(Ir::Pipe(l, Rc::new(Ir::Get(k)))));
        }
        Ok(Rc::new(match i {
            Index::Name(n) => Ir::Get(n.as_str().into()),
            Index::Text(s) => {
                let k = self.compile_text(s, None, scope)?;
                Ir::Index(self.compile_term(t, scope)?, k)
            }
            Index::At(q) => {
                let k = self.compile(q, scope)?;
                Ir::Index(self.compile_term(t, scope)?, k)
            }
            Index::Slice(start, end) => {
                let mut bound = |q: &Option<Query>| match q {
                    Some(q) => self.compile(q, scope),
                    None => Ok(Rc::new(Ir::Const(Null))),
                };
                let (start, end) = (bound(start)?, bound(end)?);
                Ir::Slice(self.compile_term(t, scope)?, end, start)
            }
        }))
    }

    /// Joins the parts of a string, each through `f` (tostring without a format).
    fn compile_text(&mut self, t: &Text, f: Option<&Kind>, scope: &mut Scope) -> Compiled {
        let parts = match t {
            Text::Plain(s) => return Ok(Rc::new(Ir::Const(s.as_str().into()))),
            Text::Parts(parts) => parts,
        };
        let tostring = Kind::Call("tostring".into(), vec![]);
        let f = f.unwrap_or(&tostring);
        let mut whole: Option<Query> = None;
        for part in parts {
            let literal = matches!(&part.body, Body::Term(t) if matches!(t.kind, Kind::Text(_)));
            let part = if literal {
                part.clone()
            } else {
                binary("|", part.clone(), term(f.clone()))
            };
            whole = Some(match whole {
                Some(q) => binary("+", q, part),
                None => part,
            });
        }
        self.compile(&whole.unwrap_or_default(), scope)
    }

    fn compile_kind(&mut self, k: &Kind, scope: &mut Scope) -> Compiled {
        if let Some(v) = k.constant() {
            return Ok(Rc::new(Ir::Const(v)));
        }
        let identity = Term {
            kind: Kind::Identity,
            suffixes: vec![],
        };
        Ok(Rc::new(match k {
            Kind::Identity => Ir::Id,
            Kind::Recurse => return self.call("recurse", &[], scope),
            Kind::Const(v) => Ir::Const(v.clone()),
            Kind::Index(i) => return self.compile_index(&identity, i, scope),
            Kind::Call(name, args) => return self.call(name, args, scope),
            Kind::Number(n) => Ir::Const(parse_number(n)),
            Kind::Sign(minus, t) => {
                let t = self.compile_term(t, scope)?;
                let f = if *minus { "_negate" } else { "_plus" };
                Ir::Pipe(t, Rc::new(Ir::Native(f, vec![])))
            }
            Kind::Format(name, text) => {
                let f = match format_function(name) {
                    Some(f) => Kind::Call(f.into(), vec![]),
                    None => Kind::Call(
                        "format".into(),
                        vec![term(Kind::Text(Text::Plain(name[1..].into())))],
                    ),
                };
                return match text {
                    Some(t) => self.compile_text(t, Some(&f), scope),
                    None => self.compile_kind(&f, scope),
                };
            }
            Kind::Text(t) => return self.compile_text(t, None, scope),
            Kind::Object(entries) => {
                let mut out = vec![];
                for (key, value) in entries {
                    let (key, own) = match key {
                        Key::Name(n) if n.starts_with('$') => {
                            let var = self.call(n, &[], scope)?;
                            // {$foo} is {foo: $foo}, while {$foo: 1} has the value of $foo as key.
                            match value {
                                Some(_) => (var, None),
                                None => (Rc::new(Ir::Const(n[1..].into())), Some(var)),
                            }
                        }
                        Key::Name(n) => (Rc::new(Ir::Const(n.as_str().into())), None),
                        Key::Text(t) => (self.compile_text(t, None, scope)?, None),
                        Key::Query(q) => (self.compile(q, scope)?, None),
                    };
                    let value = match value {
                        Some(q) => Some(self.compile(q, scope)?),
                        None => own,
                    };
                    out.push((key, value));
                }
                Ir::Object(out)
            }
            Kind::Array(None) => Ir::Const(arr(vec![])),
            Kind::Array(Some(q)) => Ir::Array(self.compile(q, scope)?),
            Kind::If(branches, other) => {
                let mut tests = vec![];
                for (test, then) in branches {
                    let test = self.compile(test, scope)?;
                    tests.push((test, self.compile(then, scope)?));
                }
                let mut other = other.as_ref().map(|q| self.compile(q, scope)).transpose()?;
                for (test, then) in tests.into_iter().rev() {
                    other = Some(Rc::new(Ir::If(test, then, other)));
                }
                return other.ok_or_else(String::new);
            }
            Kind::Try(body, catch) => {
                let body = self.compile(body, scope)?;
                let catch = catch.as_ref().map(|q| self.compile(q, scope)).transpose()?;
                Ir::Try(body, catch)
            }
            Kind::Reduce(source, patterns, start, update) => {
                let start = self.compile(start, scope)?;
                let source = self.compile(source, scope)?;
                Ir::Reduce(source, start, self.bindings(patterns, update, None, scope)?)
            }
            Kind::Foreach(source, patterns, start, update, extract) => {
                let start = self.compile(start, scope)?;
                let source = self.compile(source, scope)?;
                let b = self.bindings(patterns, update, extract.as_ref(), scope)?;
                Ir::Foreach(source, start, b)
            }
            Kind::Label(name, body) => {
                scope.push((name.clone(), Sort::Label));
                let body = self.compile(body, scope)?;
                scope.pop();
                Ir::Label(body)
            }
            Kind::Break(name) => {
                let found = scope
                    .iter()
                    .rev()
                    .position(|(n, s)| n == name && *s == Sort::Label);
                Ir::Break(found.ok_or(format!("label not defined: {name}"))?)
            }
            Kind::Group(q) => return self.compile(q, scope),
        }))
    }

    /// The last argument is compiled, and so fails, first.
    fn args(
        &mut self,
        args: &[Query],
        scope: &mut Scope,
    ) -> std::result::Result<Vec<Code>, String> {
        let mut out = vec![];
        for a in args.iter().rev() {
            out.push(self.compile(a, scope)?);
        }
        out.reverse();
        Ok(out)
    }

    fn call(&mut self, name: &str, args: &[Query], scope: &mut Scope) -> Compiled {
        let n = args.len();
        let found = scope.iter().rev().position(|(own, sort)| {
            own == name
                && match sort {
                    Sort::Function(params) => *params == n,
                    Sort::Arg | Sort::Var => n == 0,
                    Sort::Label => false,
                }
        });
        if let Some(at) = found {
            return Ok(Rc::new(match scope[scope.len() - 1 - at].1 {
                Sort::Var => Ir::Var(at),
                Sort::Arg => Ir::Arg(at),
                _ => Ir::Call(at, self.args(args, scope)?),
            }));
        }
        if n == 0 && (name == "$ENV" || name == "env") {
            let vars = std::env::vars_os().filter(|(k, _)| !k.is_empty());
            let text = |s: std::ffi::OsString| -> Rc<str> { s.to_string_lossy().into() };
            let env = vars.map(|(k, v)| (text(k), Str(text(v)))).collect();
            return Ok(Rc::new(Ir::Const(Obj(Rc::new(env)))));
        }
        if name.starts_with('$') {
            return Err(format!("variable not defined: {name}"));
        }
        if let Some(at) = self.builtin(name, n)? {
            return Ok(Rc::new(Ir::Builtin(at, self.args(args, scope)?)));
        }
        let Some(native) = native_name(name, n) else {
            return Err(format!("function not defined: {name}/{n}"));
        };
        if native == "input" {
            return Err("input(s)/0 is not allowed".into());
        }
        if native == "_last" || native == "path" || native == "getpath" || native == "debug" {
            let arg = self.compile(&args[0], scope)?;
            return Ok(Rc::new(match native {
                "path" => Ir::Path(arg),
                "getpath" => Ir::GetPath(arg),
                _ => return Err(format!("function not defined: {name}/{n}")),
            }));
        }
        let mut code = self.args(args, scope)?;
        if native == "_range"
            && let (Some(c), Some(b), Some(a)) = (code.pop(), code.pop(), code.pop())
        {
            return Ok(Rc::new(Ir::Range([a, b, c])));
        }
        Ok(Rc::new(Ir::Native(native, code)))
    }

    /// The function BUILTINS defines, compiled on first use.
    fn builtin(&mut self, name: &str, n: usize) -> std::result::Result<Option<usize>, String> {
        if let Some(at) = self.known.get(&(name.to_string(), n)) {
            return Ok(Some(*at));
        }
        if name == "last" && n == 1 {
            // Written with a private function in gojq.
            return self.special(name, Ir::Last(Rc::new(Ir::Arg(0))));
        }
        let start = |line: &&str| {
            let rest = line.strip_prefix("def ").and_then(|l| l.strip_prefix(name));
            let params = |r: &str| match r.strip_prefix('(') {
                Some(r) => r.split(')').next().map_or(0, |p| p.split(';').count()),
                None => 0,
            };
            rest.is_some_and(|r| r.starts_with([':', '(']) && params(r) == n)
        };
        let Some(line) = BUILTINS.lines().find(start) else {
            return Ok(None);
        };
        let def = match Parser::new(line).program() {
            Ok(mut p) if p.query.defs.len() == 1 => p.query.defs.remove(0),
            _ => return Err(format!("broken builtin: {name}")),
        };
        let f = Rc::new(Function {
            params: def.params,
            body: OnceCell::new(),
        });
        let at = self.add(name, n, f.clone());
        self.compile_body(&f, &def.body, &mut vec![])?;
        Ok(Some(at))
    }

    fn add(&mut self, name: &str, n: usize, f: Rc<Function>) -> usize {
        let mut all = self.functions.borrow_mut();
        all.push(f);
        self.known.insert((name.into(), n), all.len() - 1);
        all.len() - 1
    }

    fn special(&mut self, name: &str, body: Ir) -> std::result::Result<Option<usize>, String> {
        let f = Rc::new(Function {
            params: vec!["g".into()],
            body: OnceCell::new(),
        });
        let _ = f.body.set(Rc::new(body));
        Ok(Some(self.add(name, 1, f)))
    }
}

/// The names a pattern binds that are not bound since `from`.
fn pattern_names(p: &Pattern, from: usize, scope: &mut Scope) {
    let mut add = |name: &String| {
        if !scope[from..].iter().any(|(n, _)| n == name) {
            scope.push((name.clone(), Sort::Var));
        }
    };
    match p {
        Pattern::Var(name) => add(name),
        Pattern::Array(items) => {
            for p in items {
                pattern_names(p, from, scope);
            }
        }
        Pattern::Object(entries) => {
            for (key, value) in entries {
                if let Key::Name(n) = key
                    && n.starts_with('$')
                {
                    pattern_names(&Pattern::Var(n.clone()), from, scope);
                }
                if let Some(p) = value {
                    pattern_names(p, from, scope);
                }
            }
        }
    }
}

/// Why a run stopped.
enum Stop {
    Error(Thrown),
    /// An error of what consumes a try's results, which that try must not catch.
    Beyond(Box<Stop>),
    Break(u64),
    /// halt, or halt_error with its value.
    Halt(Option<Val>),
    /// The output is gone.
    Output(Fault),
}

impl From<Thrown> for Stop {
    fn from(t: Thrown) -> Stop {
        Stop::Error(t)
    }
}

type Run = std::result::Result<(), Stop>;

/// Where a value was found, for path(f): its key, what it was found in and the value there.
struct Place {
    key: Option<Val>,
    up: Option<Rc<Place>>,
    value: Val,
}

/// A value on its way through a query. `at` is set inside path(f).
#[derive(Clone)]
struct Item {
    v: Val,
    at: Option<Rc<Place>>,
}

impl Item {
    fn plain(v: Val) -> Item {
        Item { v, at: None }
    }

    /// Another value; the place stays the one of the last value that had one, as in gojq.
    fn with(&self, v: Val) -> Item {
        Item {
            v,
            at: self.at.clone(),
        }
    }

    fn child(&self, key: Val, v: Val) -> Item {
        let at = self.at.as_ref().map(|up| {
            Rc::new(Place {
                key: Some(key),
                up: Some(up.clone()),
                value: v.clone(),
            })
        });
        Item { v, at }
    }

    /// Whether the value is still the one at its place, so a path to it exists.
    fn intact(&self) -> bool {
        let Some(at) = &self.at else { return true };
        match (&self.v, &at.value) {
            (Arr(a), Arr(b)) => Rc::ptr_eq(a, b) || (a.is_empty() && b.is_empty()),
            (Obj(a), Obj(b)) => Rc::ptr_eq(a, b),
            (Float(a), Float(b)) => a == b || (a.is_nan() && b.is_nan()),
            (Int(a), Int(b)) => a == b,
            (Str(a), Str(b)) => a == b,
            (Bool(a), Bool(b)) => a == b,
            (Lit(a), Lit(b)) => a == b,
            (Null, Null) => true,
            _ => false,
        }
    }

    fn check(&self) -> Run {
        if self.intact() {
            return Ok(());
        }
        Ok(throw(format!("invalid path against: {}", self.v.typed()))?)
    }
}

#[derive(Clone)]
enum Bound {
    Var(Val),
    Label(u64),
    Function(Rc<Function>),
    Arg(Code, Env),
}

struct Frame {
    bound: Bound,
    up: Env,
}

/// The bindings in reach, the newest first.
type Env = Option<Rc<Frame>>;

fn bind(up: &Env, bound: Bound) -> Env {
    Some(Rc::new(Frame {
        bound,
        up: up.clone(),
    }))
}

fn look(env: &Env, depth: usize) -> &Env {
    let mut at = env;
    for _ in 0..depth {
        if let Some(f) = at {
            at = &f.up;
        }
    }
    at
}

type Out<'a> = &'a mut dyn FnMut(Item) -> Run;

struct Machine {
    functions: Vec<Rc<Function>>,
    labels: Cell<u64>,
    /// The lowest address the stack may reach.
    floor: usize,
    regexes: RefCell<HashMap<String, Rc<regex::Regex>>>,
}

impl Machine {
    fn eval(&self, code: &Ir, env: &Env, it: Item, out: Out) -> Run {
        let marker = 0u8;
        if (&raw const marker as usize) < self.floor {
            return Ok(throw("the query recurses too deeply")?);
        }
        match code {
            Ir::Id => out(it),
            Ir::Const(v) => out(it.with(v.clone())),
            Ir::Pipe(l, r) => match &**l {
                Ir::Id => self.eval(r, env, it, out),
                l => self.eval(l, env, it, &mut |x| self.eval(r, env, x, out)),
            },
            Ir::Comma(l, r) => {
                self.eval(l, env, it.clone(), out)?;
                self.eval(r, env, it, out)
            }
            Ir::Alt(l, r) => {
                let mut found = false;
                self.eval(l, env, it.clone(), &mut |x| {
                    if !x.v.truthy() {
                        return Ok(());
                    }
                    found = true;
                    out(x)
                })?;
                if found {
                    return Ok(());
                }
                self.eval(r, env, it, out)
            }
            Ir::And(l, r) | Ir::Or(l, r) => {
                let and = matches!(code, Ir::And(..));
                self.eval(l, env, Item::plain(it.v.clone()), &mut |x| {
                    if x.v.truthy() != and {
                        return out(it.with(Bool(!and)));
                    }
                    self.eval(r, env, Item::plain(it.v.clone()), &mut |x| {
                        out(it.with(Bool(x.v.truthy())))
                    })
                })
            }
            Ir::If(test, then, other) => self.eval(
                test,
                env,
                Item::plain(it.v.clone()),
                &mut |x| match (x.v.truthy(), other) {
                    (true, _) => self.eval(then, env, it.clone(), out),
                    (false, Some(other)) => self.eval(other, env, it.clone(), out),
                    (false, None) => out(it.clone()),
                },
            ),
            Ir::Try(body, catch) => {
                let result = self.eval(body, env, it.clone(), &mut |x| {
                    out(x).map_err(|e| match e {
                        Stop::Error(_) | Stop::Beyond(_) => Stop::Beyond(Box::new(e)),
                        e => e,
                    })
                });
                match (result, catch) {
                    (Err(Stop::Beyond(e)), _) => Err(*e),
                    (Err(Stop::Error(e)), Some(catch)) => {
                        let v = match e {
                            Thrown::Msg(m) => m.into(),
                            Thrown::Value(v) => v,
                        };
                        self.eval(catch, env, it.with(v), out)
                    }
                    (Err(Stop::Error(_)), None) => Ok(()),
                    (r, _) => r,
                }
            }
            Ir::Bind(l, b) => self.eval(l, env, Item::plain(it.v.clone()), &mut |x| {
                self.patterns(b, &x.v, env, &mut |env, way| {
                    self.eval(&way.body, env, it.clone(), out)
                })
            }),
            Ir::Reduce(source, start, b) => self.eval(start, env, it.clone(), &mut |s| {
                let mut state = s.v;
                self.eval(source, env, it.clone(), &mut |x| {
                    self.patterns(b, &x.v, env, &mut |env, way| {
                        let input = x.with(state.clone());
                        self.eval(&way.body, env, input, &mut |y| {
                            state = y.v;
                            Ok(())
                        })
                    })
                })?;
                out(it.with(std::mem::take(&mut state)))
            }),
            Ir::Foreach(source, start, b) => self.eval(start, env, it.clone(), &mut |s| {
                let mut state = s.v;
                self.eval(source, env, it.clone(), &mut |x| {
                    self.patterns(b, &x.v, env, &mut |env, way| {
                        let input = x.with(state.clone());
                        self.eval(&way.body, env, input, &mut |y| {
                            state = y.v.clone();
                            match &way.extract {
                                Some(e) => self.eval(e, env, y, out),
                                None => out(y),
                            }
                        })
                    })
                })
            }),
            Ir::Label(body) => {
                let label = self.labels.get();
                self.labels.set(label + 1);
                match self.eval(body, &bind(env, Bound::Label(label)), it, out) {
                    Err(Stop::Break(l)) if l == label => Ok(()),
                    r => r,
                }
            }
            Ir::Break(at) => match look(env, *at).as_ref().map(|f| &f.bound) {
                Some(Bound::Label(l)) => Err(Stop::Break(*l)),
                _ => broken(),
            },
            Ir::Def(f, rest) => self.eval(rest, &bind(env, Bound::Function(f.clone())), it, out),
            Ir::Object(entries) => self.object(entries, env, &it, &mut vec![], out),
            Ir::Array(q) => {
                let mut items = vec![];
                self.eval(q, env, Item::plain(it.v.clone()), &mut |x| {
                    items.push(x.v);
                    Ok(())
                })?;
                out(it.with(arr(items)))
            }
            Ir::Iter => {
                if matches!(it.v, Arr(_) | Obj(_)) && !it.intact() {
                    let why = format!("invalid path on iterating against: {}", it.v.typed());
                    return Ok(throw(why)?);
                }
                match &it.v {
                    Arr(items) => {
                        for (i, v) in items.iter().enumerate() {
                            out(it.child(int(i), v.clone()))?;
                        }
                        Ok(())
                    }
                    Obj(m) => {
                        for (k, v) in m.iter() {
                            out(it.child(Str(k.clone()), v.clone()))?;
                        }
                        Ok(())
                    }
                    v => Ok(throw(format!("cannot iterate over: {}", v.typed()))?),
                }
            }
            Ir::Get(k) => {
                let v = index(&it.v, k)?;
                it.check()?;
                out(it.child(k.clone(), v))
            }
            Ir::Index(l, k) => self.eval(k, env, Item::plain(it.v.clone()), &mut |k| {
                self.eval(l, env, it.clone(), &mut |x| {
                    let v = index(&x.v, &k.v)?;
                    x.check()?;
                    out(x.child(k.v.clone(), v))
                })
            }),
            Ir::Slice(l, end, start) => {
                let input = Item::plain(it.v.clone());
                self.eval(start, env, input.clone(), &mut |s| {
                    self.eval(end, env, input.clone(), &mut |e| {
                        self.eval(l, env, it.clone(), &mut |x| {
                            let v = slice(&x.v, &e.v, &s.v)?;
                            x.check()?;
                            let key = obj([("start", s.v.clone()), ("end", e.v.clone())]);
                            out(x.child(key, v))
                        })
                    })
                })
            }
            Ir::Native(name, args) => {
                let mut values = vec![Null; args.len()];
                self.native(name, args, args.len(), &mut values, env, &it, out)
            }
            Ir::Range(args) => {
                let input = Item::plain(it.v.clone());
                self.eval(&args[2], env, input.clone(), &mut |step| {
                    self.eval(&args[1], env, input.clone(), &mut |end| {
                        self.eval(&args[0], env, input.clone(), &mut |start| {
                            for v in [&start.v, &end.v, &step.v] {
                                if v.num().is_none() {
                                    refuse("range", v)?;
                                }
                            }
                            let up = compare(&step.v, &Int(0));
                            let mut v = start.v;
                            // Runs while the step points from the value to the end.
                            while up.is_ne() && compare(&v, &end.v) == up.reverse() {
                                out(it.with(v.clone()))?;
                                v = add(&v, &step.v)?;
                            }
                            Ok(())
                        })
                    })
                })
            }
            Ir::Path(f) => self.paths(f, env, &it.v, &mut |path| out(it.with(arr(path)))),
            Ir::GetPath(p) => self.eval(p, env, Item::plain(it.v.clone()), &mut |p| {
                let v = getpath(&it.v, &p.v)?;
                it.check()?;
                let mut found = it.with(v.clone());
                if let Arr(path) = &p.v {
                    for k in path.iter() {
                        found = found.child(k.clone(), v.clone());
                    }
                }
                out(found)
            }),
            Ir::Last(g) => {
                let mut last = None;
                self.eval(g, env, it, &mut |x| {
                    last = Some(x);
                    Ok(())
                })?;
                last.map_or(Ok(()), out)
            }
            Ir::Assign(p, x) => self.eval(x, env, Item::plain(it.v.clone()), &mut |x| {
                let mut v = it.v.clone();
                self.paths(p, env, &it.v, &mut |path| {
                    v = setpath(std::mem::take(&mut v), &arr(path), x.v.clone())?;
                    Ok(())
                })?;
                out(it.with(std::mem::take(&mut v)))
            }),
            Ir::Modify(p, f) => {
                let mut v = it.v.clone();
                let mut gone = vec![];
                self.paths(p, env, &it.v, &mut |path| {
                    let path = arr(path);
                    let old = getpath(&v, &path)?;
                    match self.first(f, env, old)? {
                        Some(new) => v = setpath(std::mem::take(&mut v), &path, new)?,
                        None => gone.push(path),
                    }
                    Ok(())
                })?;
                out(it.with(delpaths(v, &arr(gone))?))
            }
            Ir::Var(at) => match look(env, *at).as_ref().map(|f| &f.bound) {
                Some(Bound::Var(v)) => out(it.with(v.clone())),
                _ => broken(),
            },
            Ir::Arg(at) => match look(env, *at).as_ref().map(|f| &f.bound) {
                Some(Bound::Arg(code, env)) => self.eval(code, env, it, out),
                _ => broken(),
            },
            Ir::Call(at, args) => {
                let own = look(env, *at);
                match own.as_ref().map(|f| &f.bound) {
                    Some(Bound::Function(f)) => self.call(f, own.clone(), args, env, it, out),
                    _ => broken(),
                }
            }
            Ir::Builtin(at, args) => self.call(&self.functions[*at], None, args, env, it, out),
        }
    }

    fn call(
        &self,
        f: &Function,
        mut own: Env,
        args: &[Code],
        env: &Env,
        it: Item,
        out: Out,
    ) -> Run {
        for a in args {
            // An argument that only names one of the caller's is that one, so recursion through
            // recurse(f) does not build a chain.
            own = match &**a {
                Ir::Arg(at) => match look(env, *at).as_ref().map(|f| &f.bound) {
                    Some(b) => bind(&own, b.clone()),
                    None => own,
                },
                _ => bind(&own, Bound::Arg(a.clone(), env.clone())),
            };
        }
        let Some(body) = f.body.get() else {
            return broken();
        };
        let values: Vec<usize> = (0..args.len())
            .filter(|i| f.params[*i].starts_with('$'))
            .map(|i| args.len() - 1 - i)
            .collect();
        self.enter(body, &values, 0, own, it, out)
    }

    /// Binds the results of the $ parameters, then runs the body.
    fn enter(&self, body: &Ir, values: &[usize], done: usize, own: Env, it: Item, out: Out) -> Run {
        let Some(at) = values.get(done) else {
            return self.eval(body, &own, it, out);
        };
        let Some(Bound::Arg(code, env)) = look(&own, at + done).as_ref().map(|f| &f.bound) else {
            return broken();
        };
        self.eval(code, env, Item::plain(it.v.clone()), &mut |x| {
            let own = bind(&own, Bound::Var(x.v));
            self.enter(body, values, done + 1, own, it.clone(), out)
        })
    }

    /// Runs a function written in Rust on every combination of its arguments' results, the first
    /// argument changing fastest.
    #[allow(clippy::too_many_arguments)]
    fn native(
        &self,
        name: &'static str,
        args: &[Code],
        left: usize,
        values: &mut Vec<Val>,
        env: &Env,
        it: &Item,
        out: Out,
    ) -> Run {
        if left == 0 {
            return match name {
                "empty" => Ok(()),
                "halt" => Err(Stop::Halt(None)),
                "halt_error" => {
                    if let Some(code) = values.first()
                        && code.int().is_none()
                    {
                        refuse("halt_error", code)?;
                    }
                    Err(Stop::Halt(
                        Some(it.v.clone()).filter(|v| !matches!(v, Null)),
                    ))
                }
                "_match" => out(it.with(self.matches(&it.v, values)?)),
                _ => out(it.with(native(name, &it.v, values)?)),
            };
        }
        let left = left - 1;
        match &*args[left] {
            // The common cases, without a callback.
            Ir::Id => values[left] = it.v.clone(),
            Ir::Const(v) => values[left] = v.clone(),
            code => {
                return self.eval(code, env, Item::plain(it.v.clone()), &mut |x| {
                    values[left] = x.v;
                    self.native(name, args, left, values, env, it, out)
                });
            }
        }
        self.native(name, args, left, values, env, it, out)
    }

    fn first(&self, f: &Ir, env: &Env, v: Val) -> std::result::Result<Option<Val>, Stop> {
        let label = self.labels.get();
        self.labels.set(label + 1);
        let mut found = None;
        match self.eval(f, env, Item::plain(v), &mut |x| {
            found = Some(x.v);
            Err(Stop::Break(label))
        }) {
            Err(Stop::Break(l)) if l == label => Ok(found),
            Err(e) => Err(e),
            Ok(()) => Ok(found),
        }
    }

    /// The paths f follows from v.
    fn paths(&self, f: &Ir, env: &Env, v: &Val, out: &mut dyn FnMut(Vec<Val>) -> Run) -> Run {
        let root = Item {
            v: v.clone(),
            at: Some(Rc::new(Place {
                key: None,
                up: None,
                value: v.clone(),
            })),
        };
        self.eval(f, env, root, &mut |x| {
            x.check()?;
            let mut path = vec![];
            let mut at = x.at.as_ref();
            while let Some(p) = at {
                path.extend(p.key.clone());
                at = p.up.as_ref();
            }
            path.reverse();
            out(path)
        })
    }

    fn object(
        &self,
        entries: &[(Code, Option<Code>)],
        env: &Env,
        it: &Item,
        done: &mut Vec<(Val, Val)>,
        out: Out,
    ) -> Run {
        let Some((key, value)) = entries.get(done.len()) else {
            let mut m = BTreeMap::new();
            for (k, v) in done.iter().rev() {
                let Str(k) = k else {
                    let why = format!("expected a string for object key but got: {}", k.typed());
                    return Ok(throw(why)?);
                };
                m.entry(k.clone()).or_insert_with(|| v.clone());
            }
            return out(it.with(Obj(Rc::new(m))));
        };
        let input = Item::plain(it.v.clone());
        self.eval(key, env, input.clone(), &mut |k| {
            let mut with = |v: Val| {
                done.push((k.v.clone(), v));
                let r = self.object(entries, env, it, done, out);
                done.pop();
                r
            };
            match value {
                Some(q) => self.eval(q, env, input.clone(), &mut |x| with(x.v)),
                None => with(index(&it.v, &k.v)?),
            }
        })
    }

    fn patterns(
        &self,
        b: &Bindings,
        v: &Val,
        env: &Env,
        then: &mut dyn FnMut(&Env, &Way) -> Run,
    ) -> Run {
        let mut env = env.clone();
        for _ in 0..b.nulls {
            env = bind(&env, Bound::Var(Null));
        }
        for (i, way) in b.ways.iter().enumerate() {
            let result = self.shape(&way.pattern, v, &env, &mut |env| then(env, way));
            match result {
                // The next alternative also takes over from an error further on.
                Err(Stop::Error(_) | Stop::Beyond(_)) if i + 1 < b.ways.len() => {}
                r => return r,
            }
        }
        Ok(())
    }

    fn shape(&self, p: &Shape, v: &Val, env: &Env, then: &mut dyn FnMut(&Env) -> Run) -> Run {
        match p {
            Shape::Var => then(&bind(env, Bound::Var(v.clone()))),
            Shape::Array(items) => {
                if !matches!(v, Null | Arr(_)) {
                    let why = format!("expected an array but got: {}", v.typed());
                    return Ok(throw(why)?);
                }
                self.array_shape(items, 0, v, env, then)
            }
            Shape::Object(entries) => self.object_shape(entries, v, env, then),
        }
    }

    fn array_shape(
        &self,
        items: &[Shape],
        i: usize,
        v: &Val,
        env: &Env,
        then: &mut dyn FnMut(&Env) -> Run,
    ) -> Run {
        let Some(p) = items.get(i) else {
            return then(env);
        };
        let own = index(v, &int(i))?;
        self.shape(p, &own, env, &mut |env| {
            self.array_shape(items, i + 1, v, env, then)
        })
    }

    fn object_shape(
        &self,
        entries: &[(Code, bool, Option<Shape>)],
        v: &Val,
        env: &Env,
        then: &mut dyn FnMut(&Env) -> Run,
    ) -> Run {
        let Some(((key, bound, value), rest)) = entries.split_first() else {
            return then(env);
        };
        self.eval(key, env, Item::plain(v.clone()), &mut |k| {
            let own = index(v, &k.v)?;
            let env = if *bound {
                bind(env, Bound::Var(own.clone()))
            } else {
                env.clone()
            };
            match value {
                Some(p) => self.shape(p, &own, &env, &mut |env| {
                    self.object_shape(rest, v, env, then)
                }),
                None => self.object_shape(rest, v, &env, then),
            }
        })
    }
}

/// Only a mistake in the compiler gets here.
fn broken() -> Run {
    Ok(throw("broken query code")?)
}

fn index(v: &Val, k: &Val) -> Answer {
    let expected =
        |what: &str, got: &Val| throw(format!("expected {what} but got: {}", got.typed()));
    match k {
        Str(k) => match v {
            Null => Ok(Null),
            Obj(m) => Ok(m.get(k).cloned().unwrap_or_default()),
            v => expected("an object", v),
        },
        Int(_) | Big(_) | Float(_) | Lit(_) => {
            let i = k.int().unwrap_or_default();
            match v {
                Null => Ok(Null),
                Arr(items) => Ok(usize::try_from(clamp(i, -1, items.len()))
                    .ok()
                    .and_then(|i| items.get(i).cloned())
                    .unwrap_or_default()),
                Str(s) => Ok(usize::try_from(clamp(i, -1, s.chars().count()))
                    .ok()
                    .and_then(|i| s.chars().nth(i))
                    .map_or(Null, |c| c.to_string().into())),
                v => expected("an array", v),
            }
        }
        Arr(xs) => match v {
            Null => Ok(Null),
            Arr(items) => Ok(positions(items, xs)),
            v => expected("an array", v),
        },
        Obj(m) => {
            if let Null = v {
                return Ok(Null);
            }
            let (Some(start), Some(end)) = (m.get("start"), m.get("end")) else {
                return expected("\"start\" and \"end\" for slicing", k);
            };
            slice(v, end, start)
        }
        k => match v {
            Arr(_) => expected("a number for indexing an array", k),
            Str(_) => expected("a number for indexing a string", k),
            _ => expected("a string for object key", k),
        },
    }
}

/// A position from the start, a negative one counted from the end, within least..=len.
fn clamp(i: i64, least: i64, len: usize) -> i64 {
    let len = len as i64;
    let i = if i < 0 { i.saturating_add(len) } else { i };
    i.clamp(least, len.max(least))
}

fn slice(v: &Val, end: &Val, start: &Val) -> Answer {
    match v {
        Null => Ok(Null),
        Arr(items) => {
            let (a, b) = span(items.len(), end, start, "an array")?;
            if (a, b) == (0, items.len()) {
                return Ok(v.clone());
            }
            Ok(arr(items[a..b].to_vec()))
        }
        Str(s) => {
            let (a, b) = span(s.chars().count(), end, start, "a string")?;
            Ok(s.chars().skip(a).take(b - a).collect::<String>().into())
        }
        v => throw(format!("expected an array but got: {}", v.typed())),
    }
}

fn span(
    len: usize,
    end: &Val,
    start: &Val,
    what: &str,
) -> std::result::Result<(usize, usize), Thrown> {
    let bound = |v: &Val, up: bool| match v.num() {
        Some(Num::F(f)) if up && ((-1.0 < f && f < 0.0) || f.is_nan()) => Ok(i64::MAX),
        Some(Num::F(f)) => Ok(Float(if up { f.ceil() } else { f.floor() })
            .int()
            .unwrap_or_default()),
        Some(_) => Ok(v.int().unwrap_or_default()),
        None => throw(format!(
            "expected a number for indexing {what} but got: {}",
            v.typed()
        )),
    };
    let a = match start {
        Null => 0,
        v => clamp(bound(v, false)?, 0, len),
    };
    let b = match end {
        Null => len as i64,
        v => clamp(bound(v, true)?, a, len),
    };
    Ok((a as usize, b as usize))
}

fn find_from(items: &[Val], xs: &[Val]) -> impl DoubleEndedIterator<Item = usize> {
    let ends = if xs.is_empty() {
        0
    } else {
        (items.len() + 1).saturating_sub(xs.len())
    };
    (0..ends).filter(move |i| xs.iter().zip(&items[*i..]).all(|(a, b)| same(b, a)))
}

fn positions(items: &[Val], xs: &[Val]) -> Val {
    arr(find_from(items, xs).map(int).collect())
}

fn getpath(v: &Val, path: &Val) -> Answer {
    let Arr(keys) = path else {
        return refuse1("getpath", v, path);
    };
    let mut at = v.clone();
    for k in keys.iter() {
        at = match index(&at, k) {
            Ok(v) => v,
            Err(e) => {
                let call = format!("getpath({})", path.preview());
                return failed(&call, v, &e.message());
            }
        };
    }
    Ok(at)
}

fn setpath(v: Val, path: &Val, new: Val) -> Answer {
    let Arr(keys) = path else {
        return refuse1("setpath", &v, path);
    };
    // Taken first: the value is changed in place when nothing else holds it.
    let (shown, set) = (v.preview(), new.preview());
    update(v, keys, new).or_else(|e| {
        throw(format!(
            "setpath({}; {set}) cannot be applied to {shown}: {}",
            path.preview(),
            e.message()
        ))
    })
}

/// Puts `new` at the path in `v`. Gone marks what is there, and creates nothing.
fn update(mut v: Val, path: &[Val], new: Val) -> Answer {
    let Some((key, rest)) = path.split_first() else {
        return Ok(new);
    };
    let delete = matches!(new, Gone);
    let wrong = |what: &str, got: &Val| throw(format!("expected {what} but got: {}", got.typed()));
    if let Gone = v {
        if matches!(key, Null | Bool(_) | Arr(_)) {
            return wrong("a string for object key", key);
        }
        return Ok(v);
    }
    match key {
        Str(k) => {
            if let Null = v {
                if delete {
                    return Ok(Null);
                }
                v = obj([]);
            }
            let Obj(m) = &mut v else {
                return wrong("an object", &v);
            };
            if delete && !m.contains_key(k) {
                return Ok(v);
            }
            let m = Rc::make_mut(m);
            let old = m.get_mut(k).map(std::mem::take).unwrap_or_default();
            m.insert(k.clone(), update(old, rest, new)?);
            Ok(v)
        }
        Int(_) | Big(_) | Float(_) | Lit(_) => {
            let i = key.int().unwrap_or_default();
            let was_null = matches!(v, Null);
            if was_null {
                v = arr(vec![]);
            }
            let Arr(items) = &mut v else {
                return wrong("an array", &v);
            };
            let at = clamp(i, -1, items.len());
            if delete && !(0..items.len() as i64).contains(&at) {
                return Ok(if was_null { Null } else { v });
            }
            if at < 0 {
                return throw(format!("array index should not be negative: {i}"));
            }
            if at == items.len() as i64 && i >= 0x2000_0000 {
                return throw(format!("array index too large: {i}"));
            }
            // Past the end, the position is as given.
            let at = if at == items.len() as i64 { i } else { at } as usize;
            let items = Rc::make_mut(items);
            let old = items.get_mut(at).map(std::mem::take).unwrap_or_default();
            let new = update(old, rest, new)?;
            if at >= items.len() {
                items.resize(at + 1, Null);
            }
            items[at] = new;
            Ok(v)
        }
        Obj(m) => {
            let was_null = matches!(v, Null);
            if was_null {
                v = arr(vec![]);
            }
            let Arr(items) = &mut v else {
                return wrong("an array", &v);
            };
            let (Some(start), Some(end)) = (m.get("start"), m.get("end")) else {
                return wrong("\"start\" and \"end\" for slicing", key);
            };
            let (a, b) = span(items.len(), end, start, "an array")?;
            if a == b && delete {
                return Ok(if was_null { Null } else { v });
            }
            match update(arr(items[a..b].to_vec()), rest, new)? {
                Arr(new) => {
                    Rc::make_mut(items).splice(a..b, new.iter().cloned());
                    Ok(v)
                }
                Gone => {
                    Rc::make_mut(items)[a..b].fill(Gone);
                    Ok(v)
                }
                other => wrong("an array", &other),
            }
        }
        key => match v {
            Arr(_) => wrong("a number for indexing an array", key),
            _ => wrong("a string for object key", key),
        },
    }
}

fn delpaths(v: Val, paths: &Val) -> Answer {
    let Arr(all) = paths else {
        return refuse1("delpaths", &v, paths);
    };
    if all.is_empty() {
        return Ok(v);
    }
    let mut all = all.to_vec();
    all.sort_by(compare);
    let shown = v.preview();
    let fail = |why: String| {
        let call = format!("delpaths({})", paths.preview());
        throw(format!("{call} cannot be applied to {shown}: {why}"))
    };
    let mut v = v;
    // Marked first and removed at the end, so that positions stay what they were.
    for p in &all {
        let Arr(keys) = p else {
            return fail(format!("expected an array but got: {}", p.typed()));
        };
        v = match update(v, keys, Gone) {
            Ok(v) => v,
            Err(e) => return fail(e.message()),
        };
    }
    Ok(prune(v))
}

fn holds_gone(v: &Val) -> bool {
    match v {
        Gone => true,
        Arr(items) => items.iter().any(holds_gone),
        Obj(m) => m.values().any(holds_gone),
        _ => false,
    }
}

fn prune(mut v: Val) -> Val {
    if !holds_gone(&v) {
        return v;
    }
    match &mut v {
        Arr(items) => {
            let items = Rc::make_mut(items);
            items.retain(|v| !matches!(v, Gone));
            for v in items {
                *v = prune(std::mem::take(v));
            }
        }
        Obj(m) => {
            let m = Rc::make_mut(m);
            m.retain(|_, v| !matches!(v, Gone));
            for v in m.values_mut() {
                *v = prune(std::mem::take(v));
            }
        }
        _ => return Null,
    }
    v
}

fn negate(v: &Val) -> Option<Val> {
    Some(match v {
        Lit(s) => Lit(s
            .strip_prefix('-')
            .map_or(format!("-{s}"), String::from)
            .into()),
        v => match v.num()? {
            Num::F(f) => Float(-f),
            n => whole(-n.wide()),
        },
    })
}

fn add(a: &Val, b: &Val) -> Answer {
    Ok(match (a, b) {
        (Str(a), Str(b)) => [&**a, &**b].concat().into(),
        (Arr(a), Arr(b)) if a.is_empty() => Arr(b.clone()),
        (Arr(a), Arr(b)) if b.is_empty() => Arr(a.clone()),
        (Arr(a), Arr(b)) => arr(a.iter().chain(b.iter()).cloned().collect()),
        (Obj(a), Obj(b)) => {
            let mut m = a.clone();
            let all = Rc::make_mut(&mut m);
            all.extend(b.iter().map(|(k, v)| (k.clone(), v.clone())));
            Obj(m)
        }
        (Null, v) | (v, Null) => v.clone(),
        _ => match (a.num(), b.num()) {
            (Some(a), Some(b)) => arith(a, b, i128::checked_add, |a, b| a + b),
            _ => return mismatch("add", a, b),
        },
    })
}

fn mismatch(what: &str, a: &Val, b: &Val) -> Answer {
    throw(format!("cannot {what}: {} and {}", a.typed(), b.typed()))
}

/// The sum of many values, joining strings, arrays and objects in place.
fn sum(values: impl Iterator<Item = Val>) -> Answer {
    let mut total = Null;
    let mut text: Option<String> = None;
    for v in values {
        match (&mut total, &v) {
            (_, Null) => continue,
            (Null, Str(s)) => {
                text.get_or_insert_default().push_str(s);
                continue;
            }
            (Arr(a), Arr(b)) => {
                Rc::make_mut(a).extend(b.iter().cloned());
                continue;
            }
            (Obj(a), Obj(b)) => {
                Rc::make_mut(a).extend(b.iter().map(|(k, v)| (k.clone(), v.clone())));
                continue;
            }
            _ => {}
        }
        if let Some(s) = text.take() {
            total = s.into();
        }
        total = add(&total, &v)?;
        if let Str(s) = &total {
            text = Some(s.to_string());
            total = Null;
        }
    }
    Ok(text.map_or(total, Val::from))
}

fn merge(a: &Object, b: &Object) -> Val {
    let mut m = (**a).clone();
    for (k, v) in b.iter() {
        let v = match (m.get(k), v) {
            (Some(Obj(a)), Obj(b)) => merge(a, b),
            _ => v.clone(),
        };
        m.insert(k.clone(), v);
    }
    Obj(Rc::new(m))
}

fn repeat(s: &str, n: f64) -> Answer {
    if less(n, 0.0) {
        return Ok(Null);
    }
    let times = n.min(f64::from(i32::MAX)) as usize;
    if s.len() as u64 * times as u64 >= i32::MAX as u64 {
        return throw(format!(
            "repeat string result too large: {} * {}",
            Val::from(s).preview(),
            Float(n).preview()
        ));
    }
    Ok(s.repeat(times).into())
}

fn split(s: &str, by: &str) -> Val {
    if s.is_empty() {
        return arr(vec![]);
    }
    if by.is_empty() {
        return arr(s.chars().map(|c| c.to_string().into()).collect());
    }
    arr(s.split(by).map(Val::from).collect())
}

fn contains(a: &Val, b: &Val) -> std::result::Result<bool, Thrown> {
    Ok(match (a, b) {
        (Str(a), Str(b)) => a.contains(&**b),
        (Arr(a), Arr(b)) => b
            .iter()
            .all(|b| a.iter().any(|a| contains(a, b).unwrap_or(false))),
        (Obj(a), Obj(b)) => {
            a.len() >= b.len()
                && b.iter()
                    .all(|(k, b)| a.get(k).is_some_and(|a| contains(a, b).unwrap_or(false)))
        }
        (Null, Null) => true,
        (Bool(a), Bool(b)) if a == b => true,
        _ => match (a.num(), b.num()) {
            (Some(a @ Num::F(_)), Some(b)) | (Some(a), Some(b @ Num::F(_))) => {
                a.float() == b.float()
            }
            (Some(a), Some(b)) => a.wide() == b.wide(),
            _ => refuse1("contains", a, b)?,
        },
    })
}

fn values_of(v: &Val) -> Option<Vec<Val>> {
    match v {
        Arr(items) => Some(items.to_vec()),
        Obj(m) => Some(m.values().cloned().collect()),
        _ => None,
    }
}

fn flatten(out: &mut Vec<Val>, items: &[Val], depth: f64) {
    for v in items {
        match v {
            Arr(own) if depth != 0.0 => flatten(out, own, depth - 1.0),
            v => out.push(v.clone()),
        }
    }
}

/// The items with their keys, sorted by key. `by` is false for sort and unique.
fn sorted(name: &str, v: &Val, x: &Val) -> std::result::Result<Vec<(Val, Val)>, Thrown> {
    let Arr(items) = v else {
        return if name.ends_with("_by") {
            refuse1(name, v, x)
        } else {
            refuse(name, v)
        };
    };
    let keys = keys_for(name, v, x)?;
    let mut all: Vec<(Val, Val)> = keys.into_iter().zip(items.iter().cloned()).collect();
    all.sort_by(|a, b| compare(&a.0, &b.0));
    Ok(all)
}

/// The keys map([f]) computed, one for each item of `v`.
fn keys_for(name: &str, v: &Val, x: &Val) -> std::result::Result<Vec<Val>, Thrown> {
    match (v, x) {
        (Arr(items), Arr(keys)) if items.len() == keys.len() => Ok(keys.to_vec()),
        (Arr(_), Arr(_)) => {
            let call = format!("{name}({})", x.preview());
            failed(&call, v, "length mismatch")
        }
        _ => refuse1(name, v, x),
    }
}

fn extreme(items: &[Val], keys: &[Val], min: bool) -> Val {
    let mut best = 0;
    for i in 1..keys.len() {
        if compare(&keys[best], &keys[i]).is_gt() == min {
            best = i;
        }
    }
    items.get(best).cloned().unwrap_or_default()
}

/// Joins the cells of @csv, @tsv and @sh.
fn row(name: &str, v: &Val, sep: &str, cell: impl Fn(&str) -> String) -> Answer {
    let Arr(items) = v else {
        return refuse(&format!("@{name}"), v);
    };
    let mut out = vec![];
    for v in items.iter() {
        out.push(match v {
            Arr(_) | Obj(_) => {
                return throw(format!(
                    "@{name} cannot format an array including: {}",
                    v.typed()
                ));
            }
            Str(s) => cell(s),
            v => match v.text() {
                t if t == "null" && name != "sh" => String::new(),
                t => t,
            },
        });
    }
    Ok(out.join(sep).into())
}

fn base64_decode(s: &str) -> std::result::Result<Vec<u8>, usize> {
    let (mut out, mut bits, mut n) = (vec![], 0u32, 0);
    let bytes = to_bytes(s);
    for (i, c) in bytes.iter().enumerate() {
        let six = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'\r' | b'\n' => continue,
            _ => return Err(i),
        };
        bits = bits << 6 | u32::from(six);
        n += 1;
        if n % 4 != 1 {
            out.push((bits >> (6 - 2 * ((n - 1) % 4))) as u8);
        }
    }
    if n % 4 == 1 {
        return Err(bytes.len() - 1);
    }
    Ok(out)
}

fn percent_decode(s: &str) -> std::result::Result<String, String> {
    let b = to_bytes(s);
    let (mut out, mut i) = (vec![], 0);
    while i < b.len() {
        if b[i] != b'%' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let code = b
            .get(i + 1..i + 3)
            .filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        let Some(code) = code.and_then(|h| std::str::from_utf8(h).ok()) else {
            let bad = from_bytes(&b[i..b.len().min(i + 3)]);
            return Err(format!("invalid URL escape {}", quoted(&bad)));
        };
        out.push(u8::from_str_radix(code, 16).unwrap_or_default());
        i += 3;
    }
    Ok(from_bytes(&out))
}

fn math1(name: &str, x: f64) -> Option<f64> {
    Some(match name {
        "sin" => x.sin(),
        "cos" => x.cos(),
        "tan" => x.tan(),
        "asin" => x.asin(),
        "acos" => x.acos(),
        "atan" => x.atan(),
        "sinh" => x.sinh(),
        "cosh" => x.cosh(),
        "tanh" => x.tanh(),
        "asinh" => x.asinh(),
        "acosh" => x.acosh(),
        "atanh" => x.atanh(),
        "floor" => x.floor(),
        "round" => x.round(),
        "nearbyint" | "rint" => x.round_ties_even(),
        "ceil" => x.ceil(),
        "trunc" => x.trunc(),
        "significand" => frexp(x).0 * 2.0,
        "fabs" => x.abs(),
        "sqrt" => x.sqrt(),
        "cbrt" => x.cbrt(),
        "exp" => x.exp(),
        "exp10" => 10f64.powf(x),
        "exp2" => x.exp2(),
        "expm1" => x.exp_m1(),
        "log" => x.ln(),
        "log10" => x.log10(),
        "log1p" => x.ln_1p(),
        "log2" => x.log2(),
        "logb" if x == 0.0 => f64::NEG_INFINITY,
        "logb" if x.is_infinite() => f64::INFINITY,
        "logb" if x.is_nan() => x,
        "logb" => (frexp(x).1 - 1) as f64,
        "gamma" | "tgamma" => library(&format!("{} | tgamma", literal(x)))?,
        "lgamma" | "erf" | "erfc" | "j0" | "j1" | "y0" | "y1" => {
            library(&format!("{} | {name}", literal(x)))?
        }
        _ => return None,
    })
}

fn math2(name: &str, x: f64, y: f64) -> Option<f64> {
    Some(match name {
        "atan2" => x.atan2(y),
        "copysign" => x.copysign(y),
        "drem" | "remainder" => {
            let r = library(&format!("remainder({}; {})", literal(x), literal(y)))?;
            if r == 0.0 { r.copysign(x) } else { r }
        }
        "fdim" if x.is_nan() || y.is_nan() => f64::NAN,
        "fdim" if x <= y => 0.0,
        "fdim" => x - y,
        "fmax" => x.max(y),
        "fmin" => x.min(y),
        "fmod" => x % y,
        "hypot" => x.hypot(y),
        "nextafter" | "nexttoward" if x.is_nan() || y.is_nan() => f64::NAN,
        "nextafter" | "nexttoward" if x == y => x,
        "nextafter" | "nexttoward" if x < y => x.next_up(),
        "nextafter" | "nexttoward" => x.next_down(),
        "ldexp" | "scalb" | "scalbln" => {
            // In steps, so that a result in range is not lost to an intermediate one out of it.
            let mut n = Float(y).int()?.clamp(-5000, 5000) as i32;
            let mut x = x;
            while n != 0 {
                let step = n.clamp(-1000, 1000);
                x *= 2f64.powi(step);
                n -= step;
            }
            x
        }
        "jn" | "yn" => library(&format!("{name}({}; {})", x as i64, literal(y)))?,
        "pow" => x.powf(y),
        _ => return None,
    })
}

fn literal(x: f64) -> String {
    match x {
        x if x.is_nan() => "nan".into(),
        x if x.is_infinite() => format!("({}infinite)", if x < 0.0 { "-" } else { "" }),
        x => format!("({x:e})"),
    }
}

fn frexp(x: f64) -> (f64, i64) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let (x, extra) = if x.is_subnormal() {
        (x * 2f64.powi(54), -54)
    } else {
        (x, 0)
    };
    let bits = x.to_bits();
    let exponent = (bits >> 52 & 0x7FF) as i64 - 1022;
    let mantissa = f64::from_bits(bits & !(0x7FF << 52) | 1022 << 52);
    (mantissa, exponent + extra)
}

/// Runs a query with jaq: what needs its libraries and has the same result there.
fn library_text(code: &str) -> Option<String> {
    use jaq_core::load::{Arena, File, Loader};
    use jaq_core::{Compiler, Ctx, Vars, data, unwrap_valr};
    let defs = jaq_core::defs().chain(jaq_std::defs());
    let arena = Arena::default();
    let modules = Loader::new(defs)
        .load(&arena, File { code, path: () })
        .ok()?;
    let filter = Compiler::default()
        .with_funs(jaq_core::funs().chain(jaq_std::funs()))
        .compile(modules)
        .ok()?;
    let ctx = Ctx::<data::JustLut<jaq_json::Val>>::new(&filter.lut, Vars::new([]));
    let mut results = filter.id.run((ctx, jaq_json::Val::Null)).map(unwrap_valr);
    Some(results.next()?.ok()?.to_string())
}

fn library(code: &str) -> Option<f64> {
    library_text(code)?.parse().ok()
}

fn native(name: &'static str, v: &Val, a: &[Val]) -> Answer {
    let text = |v: &Val| -> std::result::Result<Rc<str>, Thrown> {
        match v {
            Str(s) => Ok(s.clone()),
            v => refuse(name, v),
        }
    };
    // Both the input and the argument must be strings.
    let two = || match (v, &a[0]) {
        (Str(s), Str(t)) => Ok((s.clone(), t.clone())),
        _ => refuse1(name, v, &a[0]),
    };
    Ok(match name {
        "builtins" => {
            let mut all: Vec<(String, usize)> = BUILTINS
                .lines()
                .filter_map(|l| l.strip_prefix("def "))
                .filter_map(|l| {
                    let end = l.find([':', '('])?;
                    let params = l[end..].strip_prefix('(');
                    let n = params.map_or(0, |p| {
                        p.split(')').next().map_or(0, |p| p.split(';').count())
                    });
                    Some((l[..end].to_string(), n))
                })
                .chain(NATIVES.split_whitespace().filter_map(|n| {
                    let (name, n) = n.split_at(n.len() - 1);
                    Some((name.to_string(), n.parse().ok()?))
                }))
                .filter(|(n, _)| !n.starts_with('_'))
                .collect();
            all.sort();
            arr(all
                .into_iter()
                .map(|(n, a)| format!("{n}/{a}").into())
                .collect())
        }
        "modulemeta" => return throw(format!("cannot load module: {}", quoted(&text(v)?))),
        "length" => match v {
            Null => Int(0),
            Str(s) => int(s.chars().count()),
            Arr(items) => int(items.len()),
            Obj(m) => int(m.len()),
            Lit(s) => Lit(s.strip_prefix('-').unwrap_or(s).into()),
            v => match v.num() {
                Some(Num::F(f)) => Float(f.abs()),
                Some(n) => whole(n.wide().abs()),
                None => return refuse(name, v),
            },
        },
        "utf8bytelength" => int(to_bytes(&text(v)?).len()),
        "keys" => match v {
            Arr(items) => arr((0..items.len()).map(int).collect()),
            Obj(m) => arr(m.keys().cloned().map(Str).collect()),
            v => return refuse(name, v),
        },
        "has" => match (v, &a[0]) {
            (Null, _) => Bool(false),
            (Obj(m), Str(k)) => Bool(m.contains_key(k)),
            (Arr(items), k) if k.num().is_some() => {
                Bool((0..items.len() as i64).contains(&k.int().unwrap_or(-1)))
            }
            (v, k) => return refuse1(name, v, k),
        },
        "add" => match values_of(v) {
            Some(items) => sum(items.into_iter())?,
            None => return refuse(name, v),
        },
        "toboolean" => match v {
            Bool(b) => Bool(*b),
            Str(s) if &**s == "true" => Bool(true),
            Str(s) if &**s == "false" => Bool(false),
            Str(_) => return failed(name, v, "invalid boolean"),
            v => return refuse(name, v),
        },
        "tonumber" => match v {
            Str(s) if valid_number(s) => parse_number(s),
            Str(_) => return failed(name, v, "invalid number"),
            v if v.num().is_some() => v.clone(),
            v => return refuse(name, v),
        },
        "tostring" => Str(v.string()),
        "type" => v.kind().into(),
        "reverse" => match v {
            Arr(items) => arr(items.iter().rev().cloned().collect()),
            v => return refuse(name, v),
        },
        "contains" => Bool(contains(v, &a[0])?),
        "inside" => Bool(contains(&a[0], v)?),
        "indices" | "index" | "rindex" => {
            let points = |s: &str| s.chars().map(|c| Int(c as i64)).collect::<Vec<_>>();
            let (items, xs) = match (v, &a[0]) {
                (Null, _) => return Ok(Null),
                (Arr(items), Arr(xs)) => (items.to_vec(), xs.to_vec()),
                (Arr(items), x) => (items.to_vec(), vec![x.clone()]),
                (Str(s), Str(x)) => (points(s), points(x)),
                (v, x) => return refuse1(name, v, x),
            };
            match name {
                "indices" => positions(&items, &xs),
                "index" => find_from(&items, &xs).next().map_or(Null, int),
                _ => find_from(&items, &xs).next_back().map_or(Null, int),
            }
        }
        "startswith" => two().map(|(s, t)| Bool(s.starts_with(&*t)))?,
        "endswith" => two().map(|(s, t)| Bool(s.ends_with(&*t)))?,
        "ltrimstr" => two().map(|(s, t)| s.strip_prefix(&*t).unwrap_or(&s).into())?,
        "rtrimstr" => two().map(|(s, t)| s.strip_suffix(&*t).unwrap_or(&s).into())?,
        "trimstr" => two().map(|(s, t)| {
            let s = s.strip_prefix(&*t).unwrap_or(&s);
            s.strip_suffix(&*t).unwrap_or(s).into()
        })?,
        "ltrim" => text(v)?.trim_start().into(),
        "rtrim" => text(v)?.trim_end().into(),
        "trim" => text(v)?.trim().into(),
        "explode" => arr(text(v)?
            .chars()
            .map(|c| Int(raw_byte(c).map_or(c as i64, |_| 0xFFFD)))
            .collect()),
        "implode" => match v {
            Arr(items) => {
                let mut out = String::new();
                for i in items.iter() {
                    let Some(n) = i.int() else {
                        return refuse(name, v);
                    };
                    let c = u32::try_from(n).ok().and_then(char::from_u32);
                    out.push(c.unwrap_or('\u{FFFD}'));
                }
                out.into()
            }
            v => return refuse(name, v),
        },
        "split" => two().map(|(s, t)| split(&s, &t))?,
        "join" => {
            let Some(items) = values_of(v) else {
                return refuse1(name, v, &a[0]);
            };
            if items.is_empty() {
                return Ok("".into());
            }
            let parts = items.into_iter().enumerate().flat_map(|(i, v)| {
                let sep = if i == 0 { "".into() } else { a[0].clone() };
                let v = match v {
                    Bool(_) | Int(_) | Big(_) | Float(_) | Lit(_) => v.text().into(),
                    v => v,
                };
                [sep, v]
            });
            sum(parts)?
        }
        "ascii_downcase" => text(v)?.to_ascii_lowercase().into(),
        "ascii_upcase" => text(v)?.to_ascii_uppercase().into(),
        "tojson" => v.text().into(),
        "fromjson" => {
            let s = text(v)?;
            let mut r = Reader::new(s.as_bytes());
            let read = if r.peek().is_none() {
                Err("EOF".to_string())
            } else {
                r.value(0)
            };
            match read {
                Ok(_) if r.peek().is_some() => return refuse(name, v),
                Ok(j) => j.build(&|n| Ok(Lit(n.into()))).or_else(throw)?,
                Err(e) if e == END => return failed(name, v, "unexpected EOF"),
                Err(e) => return failed(name, v, &e),
            }
        }
        "format" => {
            let format = format!("@{}", text(&a[0])?);
            match format_function(&format) {
                Some(f) => return native(f, v, &[]),
                None => return throw(format!("format not defined: {format}")),
            }
        }
        "_tohtml" => {
            let mut out = String::new();
            for c in v.string().chars() {
                match c {
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '&' => out.push_str("&amp;"),
                    '\'' => out.push_str("&apos;"),
                    '"' => out.push_str("&quot;"),
                    c => out.push(c),
                }
            }
            out.into()
        }
        "_touri" => {
            let mut out = String::new();
            for b in to_bytes(&v.string()) {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                    out.push(b as char);
                } else {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            out.into()
        }
        "_tourid" => match percent_decode(&v.string()) {
            Ok(s) => s.into(),
            Err(e) => return failed("@urid", v, &e),
        },
        "_tocsv" => row("csv", v, ",", |s| {
            format!("\"{}\"", s.replace('"', "\"\"").replace('\0', "\\0"))
        })?,
        "_totsv" => row("tsv", v, "\t", |s| {
            s.replace('\\', "\\\\")
                .replace('\t', "\\t")
                .replace('\r', "\\r")
                .replace('\n', "\\n")
                .replace('\0', "\\0")
        })?,
        "_tosh" => {
            let all = match v {
                Arr(_) => v.clone(),
                v => arr(vec![v.clone()]),
            };
            row("sh", &all, " ", |s| {
                format!("'{}'", s.replace('\'', r"'\''").replace('\0', "\\0"))
            })?
        }
        "_tobase64" => STANDARD.encode(to_bytes(&v.string())).into(),
        "_tobase64d" => {
            let s = v.string();
            match base64_decode(s.split('=').next().unwrap_or_default()) {
                Ok(b) => from_bytes(&b).into(),
                Err(at) => {
                    let why = format!("illegal base64 data at input byte {at}");
                    return failed("@base64d", v, &why);
                }
            }
        }
        "_plus" if v.num().is_some() => v.clone(),
        "_plus" => return throw(format!("cannot plus: {}", v.typed())),
        "_negate" => match negate(v) {
            Some(v) => v,
            None => return throw(format!("cannot negate: {}", v.typed())),
        },
        "_add" => add(&a[0], &a[1])?,
        "_subtract" => match (&a[0], &a[1]) {
            (Arr(l), Arr(r)) => arr(l
                .iter()
                .filter(|l| !r.iter().any(|r| same(l, r)))
                .cloned()
                .collect()),
            (l, r) => match (l.num(), r.num()) {
                (Some(l), Some(r)) => arith(l, r, i128::checked_sub, |l, r| l - r),
                _ => return mismatch("subtract", l, r),
            },
        },
        "_multiply" => match (&a[0], &a[1]) {
            (Obj(l), Obj(r)) => merge(l, r),
            (Str(s), n) | (n, Str(s)) if n.num().is_some() => {
                repeat(s, n.float().unwrap_or_default())?
            }
            (l, r) => match (l.num(), r.num()) {
                (Some(l), Some(r)) => arith(l, r, i128::checked_mul, |l, r| l * r),
                _ => return mismatch("multiply", l, r),
            },
        },
        "_divide" => match (&a[0], &a[1]) {
            (Str(l), Str(r)) => split(l, r),
            (l, r) => match (l.num(), r.num()) {
                (Some(_), Some(n)) if n.float() == 0.0 => {
                    return throw(format!("cannot divide {} by: {}", l.typed(), r.typed()));
                }
                (Some(l), Some(r)) => {
                    let exact = |l: i128, r: i128| (l % r == 0).then(|| l / r);
                    arith(l, r, exact, |l, r| l / r)
                }
                _ => return mismatch("divide", l, r),
            },
        },
        "_modulo" => match (a[0].num(), a[1].num()) {
            (Some(l), Some(r)) => {
                if l.float().is_nan() || r.float().is_nan() {
                    return Ok(Float(f64::NAN));
                }
                let floats = matches!((l, r), (Num::F(_), _) | (_, Num::F(_)));
                let near = |n: Num| match n {
                    Num::F(f) => (f as i64).into(),
                    n if floats => (n.float() as i64).into(),
                    n => n.wide(),
                };
                let (l, r) = (near(l), near(r));
                if r == 0 {
                    // Operands of a mixed pair are shown as the floats they became.
                    return throw(format!(
                        "cannot modulo {} by: {}",
                        a[0].typed(),
                        a[1].typed()
                    ));
                }
                whole(l % r)
            }
            _ => return mismatch("modulo", &a[0], &a[1]),
        },
        "_alternative" => a[usize::from(!a[0].truthy())].clone(),
        "_equal" => Bool(same(&a[0], &a[1])),
        "_notequal" => Bool(!same(&a[0], &a[1])),
        "_greater" => Bool(compare(&a[0], &a[1]).is_gt()),
        "_less" => Bool(compare(&a[0], &a[1]).is_lt()),
        "_greatereq" => Bool(compare(&a[0], &a[1]).is_ge()),
        "_lesseq" => Bool(compare(&a[0], &a[1]).is_le()),
        "flatten" => {
            let Some(items) = values_of(v) else {
                return refuse(name, v);
            };
            let depth = match a.first() {
                None => -1.0,
                Some(d) => match d.float() {
                    None => return refuse(name, d),
                    Some(n) if less(n, 0.0) => {
                        return throw(format!(
                            "flatten depth should not be negative: {}",
                            Float(n).preview()
                        ));
                    }
                    Some(n) => n,
                },
            };
            let mut out = vec![];
            flatten(&mut out, &items, depth);
            arr(out)
        }
        "min" | "max" => match v {
            Arr(items) => extreme(items, items, name == "min"),
            v => return refuse(name, v),
        },
        "_min_by" | "_max_by" => {
            let keys = keys_for(&name[1..], v, &a[0])?;
            extreme(&values_of(v).unwrap_or_default(), &keys, name == "_min_by")
        }
        "sort" | "_sort_by" => {
            let x = a.first().unwrap_or(v);
            let all = sorted(name.trim_start_matches('_'), v, x)?;
            arr(all.into_iter().map(|(_, v)| v).collect())
        }
        "_group_by" | "unique" | "_unique_by" => {
            let x = a.first().unwrap_or(v);
            let mut groups: Vec<(Val, Vec<Val>)> = vec![];
            for (k, v) in sorted(name.trim_start_matches('_'), v, x)? {
                match groups.last_mut() {
                    Some((last, own)) if same(last, &k) => own.push(v),
                    _ => groups.push((k, vec![v])),
                }
            }
            let group = name == "_group_by";
            arr(groups
                .into_iter()
                .map(|(_, mut own)| if group { arr(own) } else { own.swap_remove(0) })
                .collect())
        }
        "frexp" | "modf" => {
            let Some(x) = v.float() else {
                return refuse(name, v);
            };
            if name == "frexp" {
                let (f, e) = frexp(x);
                arr(vec![Float(f), Int(e)])
            } else if x.is_infinite() {
                arr(vec![Float(0f64.copysign(x)), Float(x)])
            } else {
                arr(vec![Float((x - x.trunc()).copysign(x)), Float(x.trunc())])
            }
        }
        "fma" => {
            let mut n = [0.0; 3];
            for (n, a) in n.iter_mut().zip(a) {
                match a.float() {
                    Some(f) => *n = f,
                    None => return refuse(name, a),
                }
            }
            Float(n[0].mul_add(n[1], n[2]))
        }
        "infinite" => Float(f64::INFINITY),
        "nan" => Float(f64::NAN),
        "isfinite" => Bool(v.float().is_some_and(|f| !f.is_infinite())),
        "isinfinite" => Bool(v.float().is_some_and(f64::is_infinite)),
        "isnan" => Bool(v.float().is_some_and(f64::is_nan)),
        "isnormal" => Bool(v.float().is_some_and(f64::is_normal)),
        "setpath" => setpath(v.clone(), &a[0], a[1].clone())?,
        "delpaths" => delpaths(v.clone(), &a[0])?,
        "transpose" => {
            let Arr(rows) = v else {
                return refuse(name, v);
            };
            let mut out: Vec<Vec<Val>> = vec![];
            for (i, r) in rows.iter().enumerate() {
                let Arr(r) = r else {
                    return refuse(name, v);
                };
                if out.len() < r.len() {
                    out.resize(r.len(), vec![Null; rows.len()]);
                }
                for (j, v) in r.iter().enumerate() {
                    out[j][i] = v.clone();
                }
            }
            arr(out.into_iter().map(arr).collect())
        }
        "bsearch" => match v {
            Arr(items) => {
                let at = items.partition_point(|v| compare(v, &a[0]).is_lt());
                if items.get(at).is_some_and(|v| same(v, &a[0])) {
                    int(at)
                } else {
                    Int(-(at as i64) - 1)
                }
            }
            v => return refuse1(name, v, &a[0]),
        },
        "gmtime" | "localtime" | "mktime" | "strftime" | "strflocaltime" | "strptime" | "now" => {
            return clock::call(name, v, a);
        }
        "_captures" => {
            let Arr(items) = v else {
                return throw(format!("expected an array but got: {}", v.typed()));
            };
            let mut m = BTreeMap::new();
            for c in items.iter() {
                if let Obj(c) = c
                    && let Some(Str(name)) = c.get("name")
                {
                    m.insert(name.clone(), c.get("string").cloned().unwrap_or_default());
                }
            }
            Obj(Rc::new(m))
        }
        "error" => return Err(Thrown::Value(a.first().unwrap_or(v).clone())),
        name if a.is_empty() => match v.float() {
            Some(x) => Float(math1(name, x).unwrap_or(f64::NAN)),
            None => return refuse(name, v),
        },
        name => {
            let (Some(x), Some(y)) = (a[0].float(), a[1].float()) else {
                let bad = usize::from(a[0].num().is_some());
                return refuse(name, &a[bad]);
            };
            Float(math2(name, x, y).unwrap_or(f64::NAN))
        }
    })
}

impl Machine {
    /// match and test: the pattern, the flags, and whether only to test.
    fn matches(&self, v: &Val, a: &[Val]) -> Answer {
        let testing = matches!(a[2], Bool(true));
        let (s, re, flags) = match (v, &a[0], &a[1]) {
            (Str(s), Str(re), Str(flags)) => (s, re, &**flags),
            (Str(s), Str(re), Null) => (s, re, ""),
            _ => {
                let name = if testing { "test" } else { "match" };
                let call = format!("{name}({}; {})", a[0].preview(), a[1].preview());
                return refuse(&call, v);
            }
        };
        if flags.contains(|c| !matches!(c, 'g' | 'i' | 'm')) {
            let flags = quoted(flags);
            return throw(format!("unsupported regular expression flag: {flags}"));
        }
        let mut full = re.to_string();
        if flags.contains('i') {
            full.insert_str(0, "(?i)");
        }
        if flags.contains('m') {
            full.insert_str(0, "(?s)");
        }
        let known = self.regexes.borrow().get(&full).cloned();
        let re = match known {
            Some(re) => re,
            None => {
                let re = regex::Regex::new(&full).or_else(|e| {
                    let full = quoted(&full);
                    throw(format!("invalid regular expression {full}: {e}"))
                })?;
                let re = Rc::new(re);
                self.regexes.borrow_mut().insert(full, re.clone());
                re
            }
        };
        let chars: Vec<char> = s.chars().collect();
        if testing {
            return Ok(Bool(re.find(&chars, 0).is_some()));
        }
        let mut out = vec![];
        for m in re.find_all(&chars, !flags.contains('g')) {
            let part = |a: usize, b: usize| Val::from(chars[a..b].iter().collect::<String>());
            let captures = m[1..].iter().zip(&re.names).map(|(span, name)| {
                let name = name.as_deref().map_or(Null, Val::from);
                match span {
                    Some((a, b)) => obj([
                        ("name", name),
                        ("offset", int(*a)),
                        ("length", int(b - a)),
                        ("string", part(*a, *b)),
                    ]),
                    None => obj([
                        ("name", name),
                        ("offset", Int(-1)),
                        ("length", Int(0)),
                        ("string", Null),
                    ]),
                }
            });
            let (a, b) = m[0].unwrap_or_default();
            out.push(obj([
                ("offset", int(a)),
                ("length", int(b - a)),
                ("string", part(a, b)),
                ("captures", arr(captures.collect())),
            ]));
        }
        Ok(arr(out))
    }
}

/// Runs the query on a JSON document and prints each result, a scalar as plain text.
pub fn filter(doc: &[u8], query: &str, io: &Io) -> Result<()> {
    let other = |msg: String| Fault::Other(msg);
    // Queries nest deeper than a normal stack allows, as in a long recurse; the pages of a stack
    // are only used when they are reached.
    let run = |size: usize| {
        std::thread::scope(|s| {
            let work = std::thread::Builder::new().stack_size(size);
            let work = work.spawn_scoped(s, || {
                let marker = 0u8;
                let floor = (&raw const marker as usize).saturating_sub(size - size / 8);
                execute(doc, query, io, floor)
            })?;
            Ok(work.join())
        })
    };
    let done: std::io::Result<_> = run(1 << 30).or_else(|_| run(8 << 20));
    match done {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(other("the query crashed".into())),
        Err(e) => Err(other(format!("cannot start a thread: {e}"))),
    }
}

/// gh's message for a query that does not parse, with a caret under the place.
fn syntax_message(query: &str, e: &SyntaxError) -> String {
    let mut offset = e.offset.saturating_sub(e.token.len());
    let mut lines = query.split('\n').enumerate().peekable();
    let (mut line, mut text) = (1, "");
    while let Some((i, t)) = lines.next() {
        (line, text) = (i + 1, t);
        if offset <= t.len() || lines.peek().is_none() {
            break;
        }
        offset -= t.len() + 1;
    }
    let column = offset + 1;
    format!(
        "failed to parse jq expression (line {line}, column {column})\n    {text}\n    {:>column$}  {}",
        '^', e.msg
    )
}

fn execute(doc: &[u8], query: &str, io: &Io, floor: usize) -> Result<()> {
    let parsed = Parser::new(query)
        .program()
        .map_err(|e| Fault::Other(syntax_message(query, &e)))?;
    if let Some(path) = &parsed.import {
        let why = format!("cannot load module: {}", quoted(path));
        return Err(Fault::Other(why));
    }
    let mut compiler = Compiler::default();
    let code = compiler
        .compile(&parsed.query, &mut vec![])
        .map_err(Fault::Other)?;
    let input = Reader::document(doc)
        .and_then(Json::decode)
        .map_err(Fault::Other)?;
    let machine = Machine {
        functions: compiler.functions.into_inner(),
        labels: Cell::new(0),
        floor,
        regexes: RefCell::default(),
    };
    let mut buffer = vec![];
    let result = machine.eval(&code, &None, Item::plain(input), &mut |x| {
        emit(&mut buffer, &x.v, io)?;
        if buffer.len() > 1 << 16 {
            crate::output::print(&buffer).map_err(Stop::Output)?;
            buffer.clear();
        }
        Ok(())
    });
    crate::output::print(&buffer)?;
    let mut stop = match result {
        Ok(()) => return Ok(()),
        Err(stop) => stop,
    };
    while let Stop::Beyond(e) = stop {
        stop = *e;
    }
    match stop {
        Stop::Error(e) => Err(Fault::Other(e.message())),
        Stop::Halt(None) => Ok(()),
        Stop::Halt(Some(v)) => Err(Fault::Other(format!("halt error: {}", v.string()))),
        Stop::Output(f) => Err(f),
        Stop::Break(_) | Stop::Beyond(_) => Err(Fault::Other("label not defined".into())),
    }
}

/// A scalar of a JSON document as gh prints it: no quotes, and two decimals for a fraction.
pub fn plain(v: &Val) -> Option<Vec<u8>> {
    Some(match v {
        Str(s) => to_bytes(s),
        Float(f) if f.is_infinite() => (if *f > 0.0 { "+Inf" } else { "-Inf" }).into(),
        Float(f) if f.trunc() == *f => format!("{f:.0}").into(),
        Float(f) => format!("{f:.2}").into(),
        Null => vec![],
        Bool(b) => b.to_string().into(),
        _ => return None,
    })
}

fn emit(out: &mut Vec<u8>, v: &Val, io: &Io) -> Run {
    if let Some(text) = plain(v) {
        out.extend(text);
        out.push(b'\n');
        return Ok(());
    }
    let indent = if io.out_tty { "  " } else { "" };
    let mut text = String::new();
    marshal(&mut text, v).map_err(|e| Stop::Output(Fault::Other(e)))?;
    if !io.color && !io.out_tty {
        out.extend(text.as_bytes());
        out.push(b'\n');
        return Ok(());
    }
    let mut pretty = String::new();
    let doc = Reader::document(text.as_bytes()).map_err(|e| Stop::Output(Fault::Other(e)))?;
    let how = if io.color { Escape::Go } else { Escape::Html };
    prettify(&mut pretty, &doc, indent, io.color, how, 0);
    out.extend(pretty.as_bytes());
    out.push(b'\n');
    Ok(())
}

/// Go's json.Marshal.
pub fn marshal(out: &mut String, v: &Val) -> std::result::Result<(), String> {
    match v {
        Float(f) if !f.is_finite() => {
            let name = match f {
                f if f.is_nan() => "NaN",
                f if *f > 0.0 => "+Inf",
                _ => "-Inf",
            };
            return Err(format!("json: unsupported value: {name}"));
        }
        Str(s) => quote(out, s, Escape::Html),
        Arr(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                marshal(out, v)?;
            }
            out.push(']');
        }
        Obj(m) => {
            out.push('{');
            for (i, (k, v)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                quote(out, k, Escape::Html);
                out.push(':');
                marshal(out, v)?;
            }
            out.push('}');
        }
        v => v.write(out, usize::MAX),
    }
    Ok(())
}

/// Indented JSON, in gh's colors when `color` is on.
pub fn prettify(out: &mut String, v: &Json, indent: &str, color: bool, how: Escape, depth: usize) {
    let paint = |out: &mut String, code: &str, text: &str| {
        if color && !code.is_empty() {
            out.push_str(&format!("\x1b[{code}m{text}\x1b[m"));
        } else {
            out.push_str(text);
        }
    };
    const DELIMITER: &str = "1;38";
    let line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.push_str(&indent.repeat(depth));
    };
    let text = |s: &str| {
        let mut out = String::new();
        quote(&mut out, s, how);
        out
    };
    match v {
        Json::Null => paint(out, "36", "null"),
        Json::Bool(b) => paint(out, "33", &b.to_string()),
        Json::Num(n) => out.push_str(n),
        Json::Str(s) => paint(out, "32", &text(s)),
        Json::Arr(items) => {
            paint(out, DELIMITER, "[");
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    paint(out, DELIMITER, ",");
                }
                line(out, depth + 1);
                prettify(out, v, indent, color, how, depth + 1);
            }
            if !items.is_empty() {
                line(out, depth);
            }
            paint(out, DELIMITER, "]");
        }
        Json::Obj(entries) => {
            paint(out, DELIMITER, "{");
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    paint(out, DELIMITER, ",");
                }
                line(out, depth + 1);
                paint(out, "1;34", &text(k));
                paint(out, DELIMITER, ":");
                out.push(' ');
                prettify(out, v, indent, color, how, depth + 1);
            }
            if !entries.is_empty() {
                line(out, depth);
            }
            paint(out, DELIMITER, "}");
        }
    }
}

/// Go's regexp: RE2 syntax, the leftmost match, the first alternative, linear time.
pub mod regex {
    type Error = String;
    type Span = Option<(usize, usize)>;

    /// The Unicode classes known by name; Go has all of them.
    type Class = fn(char) -> bool;

    #[derive(Clone, Debug)]
    enum Item {
        Range(char, char),
        Class(Class, bool),
    }

    #[derive(Clone, Debug)]
    struct Set {
        items: Vec<Item>,
        negated: bool,
        fold: bool,
    }

    impl Set {
        fn has(&self, c: char) -> bool {
            let one = |c: char| {
                self.items.iter().any(|i| match i {
                    Item::Range(a, b) => (*a..=*b).contains(&c),
                    Item::Class(f, yes) => f(c) == *yes,
                })
            };
            let found = one(c)
                || (self.fold
                    && (c.to_lowercase().any(one)
                        || c.to_uppercase().any(one)
                        // The two that fold to ASCII from outside it.
                        || (c.eq_ignore_ascii_case(&'k') && one('\u{212A}'))
                        || (c.eq_ignore_ascii_case(&'s') && one('\u{17F}'))));
            found != self.negated
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Edge {
        TextStart,
        TextEnd,
        LineStart,
        LineEnd,
        Word,
        NotWord,
    }

    #[derive(Clone, Debug)]
    enum Node {
        Empty,
        Set(Set),
        Edge(Edge),
        Group(usize, Box<Node>),
        All(Vec<Node>),
        Any(Vec<Node>),
        /// At least, at most, and whether as many as possible.
        Repeat(Box<Node>, usize, Option<usize>, bool),
    }

    enum Step {
        Set(Set),
        Edge(Edge),
        /// Tries the first, then the second.
        Fork(usize, usize),
        Jump(usize),
        Save(usize),
        Done,
    }

    pub struct Regex {
        steps: Vec<Step>,
        /// The name of each group after the whole match.
        pub names: Vec<Option<String>>,
    }

    #[derive(Clone, Copy, Default)]
    struct Flags {
        fold: bool,
        lines: bool,
        dot_all: bool,
        lazy: bool,
    }

    struct Parser<'a> {
        src: &'a str,
        at: usize,
        flags: Flags,
        names: Vec<Option<String>>,
    }

    fn fail<T>(what: &str, text: &str) -> Result<T, Error> {
        Err(format!("error parsing regexp: {what}: `{text}`"))
    }

    fn word(c: char) -> bool {
        c.is_ascii_alphanumeric() || c == '_'
    }

    fn space(c: char) -> bool {
        matches!(c, '\t' | '\n' | '\u{c}' | '\r' | ' ')
    }

    fn mark(c: char) -> bool {
        matches!(c as u32, 0x300..=0x36F | 0x483..=0x489 | 0x591..=0x5BD | 0x610..=0x61A
            | 0x64B..=0x65F | 0x900..=0x903 | 0x93A..=0x94F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F)
    }

    fn symbol(c: char) -> bool {
        matches!(c, '$' | '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~' | '¢'..='©' | '¬' | '®'..='±'
            | '´' | '¸' | '×' | '÷' | '\u{20A0}'..='\u{20CF}' | '\u{2100}'..='\u{214F}'
            | '\u{2190}'..='\u{23FF}' | '\u{2500}'..='\u{27BF}' | '\u{1F000}'..='\u{1FAFF}')
            && !matches!(c, '§' | '«')
    }

    fn punctuation(c: char) -> bool {
        (c.is_ascii_punctuation() && !symbol(c))
            || matches!(c, '¡' | '§' | '«' | '¶' | '·' | '»' | '¿' | '\u{2010}'..='\u{2027}'
                | '\u{2030}'..='\u{205E}' | '\u{3001}'..='\u{3003}' | '\u{3008}'..='\u{3011}')
    }

    fn unicode_class(name: &str) -> Option<Class> {
        Some(match name {
            "Any" => |_| true,
            "L" => |c| c.is_alphabetic() && !mark(c) && !c.is_numeric(),
            "Lu" => char::is_uppercase,
            "Ll" => char::is_lowercase,
            "M" | "Mn" => mark,
            "N" => char::is_numeric,
            "Nd" => |c| {
                c.is_numeric()
                    && (c.is_ascii_digit()
                        || (c as u32) >= 0x660
                            && c.to_string().parse::<f64>().is_err()
                            && !matches!(c as u32, 0x2070..=0x2189 | 0x2460..=0x24FF | 0x3007..=0x3029))
            },
            "P" => punctuation,
            "S" => symbol,
            "Z" | "Zs" => |c| c.is_whitespace() && !c.is_control(),
            "C" | "Cc" => char::is_control,
            "Latin" => |c| {
                c.is_alphabetic()
                    && matches!(c as u32, 0x41..=0x24F | 0x1E00..=0x1EFF | 0x2C60..=0x2C7F | 0xA720..=0xA7FF | 0xFF21..=0xFF5A)
            },
            "Greek" => |c| matches!(c as u32, 0x370..=0x3FF | 0x1F00..=0x1FFF),
            "Cyrillic" => {
                |c| matches!(c as u32, 0x400..=0x52F | 0x1C80..=0x1C8F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F)
            }
            "Hebrew" => |c| matches!(c as u32, 0x591..=0x5F4 | 0xFB1D..=0xFB4F),
            "Arabic" => {
                |c| matches!(c as u32, 0x600..=0x6FF | 0x750..=0x77F | 0x8A0..=0x8FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFC)
            }
            "Thai" => |c| matches!(c as u32, 0xE01..=0xE3A | 0xE40..=0xE5B),
            "Han" => {
                |c| matches!(c as u32, 0x2E80..=0x2FD5 | 0x3005 | 0x3007 | 0x3021..=0x3029 | 0x3038..=0x303B | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAD9 | 0x20000..=0x3FFFF)
            }
            "Hiragana" => |c| matches!(c as u32, 0x3041..=0x3096 | 0x309D..=0x309F),
            "Katakana" => {
                |c| matches!(c as u32, 0x30A1..=0x30FA | 0x30FD..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D)
            }
            "Hangul" => {
                |c| matches!(c as u32, 0x1100..=0x11FF | 0x3131..=0x318E | 0xA960..=0xA97C | 0xAC00..=0xD7A3)
            }
            _ => return None,
        })
    }

    fn ascii_class(name: &str) -> Option<Class> {
        Some(match name {
            "alnum" => |c| c.is_ascii_alphanumeric(),
            "alpha" => |c| c.is_ascii_alphabetic(),
            "ascii" => |c| c.is_ascii(),
            "blank" => |c| matches!(c, ' ' | '\t'),
            "cntrl" => |c| c.is_ascii_control(),
            "digit" => |c| c.is_ascii_digit(),
            "graph" => |c| c.is_ascii_graphic(),
            "lower" => |c| c.is_ascii_lowercase(),
            "print" => |c| c.is_ascii_graphic() || c == ' ',
            "punct" => |c| c.is_ascii_punctuation(),
            "space" => |c| space(c) || c == '\u{b}',
            "upper" => |c| c.is_ascii_uppercase(),
            "word" => word,
            "xdigit" => |c| c.is_ascii_hexdigit(),
            _ => return None,
        })
    }

    impl Parser<'_> {
        fn rest(&self) -> &str {
            &self.src[self.at..]
        }

        fn peek(&self) -> Option<char> {
            self.rest().chars().next()
        }

        fn next(&mut self) -> Option<char> {
            let c = self.peek()?;
            self.at += c.len_utf8();
            Some(c)
        }

        fn accept(&mut self, s: &str) -> bool {
            let yes = self.rest().starts_with(s);
            if yes {
                self.at += s.len();
            }
            yes
        }

        fn one(&self, c: char) -> Node {
            Node::Set(Set {
                items: vec![Item::Range(c, c)],
                negated: false,
                fold: self.flags.fold,
            })
        }

        fn alternatives(&mut self, depth: usize) -> Result<Node, Error> {
            if depth > 1000 {
                return fail("expression nests too deeply", self.src);
            }
            let mut ways = vec![self.sequence(depth)?];
            while self.accept("|") {
                ways.push(self.sequence(depth)?);
            }
            Ok(if ways.len() == 1 {
                ways.remove(0)
            } else {
                Node::Any(ways)
            })
        }

        fn sequence(&mut self, depth: usize) -> Result<Node, Error> {
            let mut all: Vec<Node> = vec![];
            // Where the last repetition operator started, when nothing followed it yet.
            let mut repeated: Option<usize> = None;
            while let Some(c) = self.peek() {
                let start = self.at;
                let node = match c {
                    '|' | ')' => break,
                    '*' | '+' | '?' | '{' => {
                        let Some((least, most)) = self.count()? else {
                            self.at += 1;
                            repeated = None;
                            all.push(self.one('{'));
                            continue;
                        };
                        let lazy = self.accept("?") != self.flags.lazy;
                        if let Some(first) = repeated {
                            let text = &self.src[first..self.at];
                            return fail("invalid nested repetition operator", text);
                        }
                        let Some(node) = all.pop() else {
                            let text = &self.src[start..self.at];
                            return fail("missing argument to repetition operator", text);
                        };
                        all.push(Node::Repeat(Box::new(node), least, most, !lazy));
                        repeated = Some(start);
                        continue;
                    }
                    '(' => match self.group(depth)? {
                        Some(node) => node,
                        None => continue,
                    },
                    '[' => self.set()?,
                    '.' => {
                        self.at += 1;
                        let line = Item::Range('\n', '\n');
                        Node::Set(Set {
                            items: if self.flags.dot_all {
                                vec![]
                            } else {
                                vec![line]
                            },
                            negated: true,
                            fold: false,
                        })
                    }
                    '^' | '$' => {
                        self.at += 1;
                        Node::Edge(match (c, self.flags.lines) {
                            ('^', true) => Edge::LineStart,
                            ('^', false) => Edge::TextStart,
                            (_, true) => Edge::LineEnd,
                            (_, false) => Edge::TextEnd,
                        })
                    }
                    '\\' => {
                        if self.accept("\\Q") {
                            let text = self.rest().to_string();
                            let (text, end) = match text.split_once("\\E") {
                                Some((t, _)) => (t, t.len() + 2),
                                None => (&*text, text.len()),
                            };
                            self.at += end;
                            all.extend(text.chars().map(|c| self.one(c)));
                            repeated = None;
                            continue;
                        }
                        self.escape()?
                    }
                    c => {
                        self.at += c.len_utf8();
                        self.one(c)
                    }
                };
                repeated = None;
                all.push(node);
            }
            Ok(match all.len() {
                0 => Node::Empty,
                1 => all.remove(0),
                _ => Node::All(all),
            })
        }

        /// *, +, ?, {n}, {n,} or {n,m}; None for a brace that is plain text.
        fn count(&mut self) -> Result<Option<(usize, Option<usize>)>, Error> {
            if self.accept("*") {
                return Ok(Some((0, None)));
            }
            if self.accept("+") {
                return Ok(Some((1, None)));
            }
            if self.accept("?") {
                return Ok(Some((0, Some(1))));
            }
            let Some(end) = self.rest().find('}') else {
                return Ok(None);
            };
            let inside = &self.rest()[1..end];
            let number = |s: &str| {
                let plain = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
                let plain = plain && (s.len() == 1 || !s.starts_with('0'));
                plain.then(|| s.parse::<usize>().unwrap_or(usize::MAX))
            };
            let (least, most) = match inside.split_once(',') {
                None => (number(inside), number(inside).map(Some)),
                Some((a, "")) => (number(a), Some(None)),
                Some((a, b)) => (number(a), number(b).map(Some)),
            };
            let (Some(least), Some(most)) = (least, most) else {
                return Ok(None);
            };
            if least > 1000 || most.is_some_and(|m| m > 1000 || m < least) {
                return fail("invalid repeat count", &self.rest()[..=end]);
            }
            self.at += end + 1;
            Ok(Some((least, most)))
        }

        /// A group, or None for flags that apply to what follows.
        fn group(&mut self, depth: usize) -> Result<Option<Node>, Error> {
            let start = self.at;
            let before = self.flags;
            let mut slot = None;
            if self.accept("(?P<") || self.accept("(?<") {
                let Some(end) = self.rest().find('>') else {
                    return fail("invalid named capture", &self.src[start..]);
                };
                let name = self.rest()[..end].to_string();
                if name.is_empty() || !name.chars().all(word) {
                    let text = &self.src[start..=self.at + end];
                    return fail("invalid named capture", text);
                }
                if self.names.contains(&Some(name.clone())) {
                    return fail("duplicate capture group name", &name);
                }
                self.at += end + 1;
                self.names.push(Some(name));
                slot = Some(self.names.len());
            } else if self.accept("(?") {
                let mut on = true;
                let mut signed = false;
                loop {
                    let c = self.next();
                    match c {
                        Some('i') => self.flags.fold = on,
                        Some('m') => self.flags.lines = on,
                        Some('s') => self.flags.dot_all = on,
                        Some('U') => self.flags.lazy = on,
                        Some('-') if on => {
                            (on, signed) = (false, true);
                            continue;
                        }
                        Some(c @ (':' | ')')) if !signed => {
                            if c == ')' {
                                return Ok(None);
                            }
                            break;
                        }
                        None => return fail("missing closing )", self.src),
                        _ => {
                            let text = &self.src[start..self.at];
                            return fail("invalid or unsupported Perl syntax", text);
                        }
                    }
                    signed = false;
                }
            } else {
                self.at += 1;
                self.names.push(None);
                slot = Some(self.names.len());
            }
            let node = self.alternatives(depth + 1)?;
            if !self.accept(")") {
                return fail("missing closing )", self.src);
            }
            self.flags = before;
            Ok(Some(match slot {
                Some(n) => Node::Group(n, Box::new(node)),
                None => node,
            }))
        }

        /// \d, \pL and the like, if one is next.
        fn class(&mut self) -> Result<Option<Item>, Error> {
            let start = self.at;
            for (text, class) in [
                ("d", (|c| c.is_ascii_digit()) as Class),
                ("s", space),
                ("w", word),
            ] {
                if self.accept(&format!("\\{text}")) {
                    return Ok(Some(Item::Class(class, true)));
                }
                if self.accept(&format!("\\{}", text.to_uppercase())) {
                    return Ok(Some(Item::Class(class, false)));
                }
            }
            let mut yes = !self.rest().starts_with("\\P");
            if !self.accept("\\p") && !self.accept("\\P") {
                return Ok(None);
            }
            let name = if self.accept("{") {
                let Some(end) = self.rest().find('}') else {
                    return fail("invalid character class range", &self.src[start..]);
                };
                let name = self.rest()[..end].to_string();
                self.at += end + 1;
                name
            } else {
                self.next().map(String::from).unwrap_or_default()
            };
            let name = match name.strip_prefix('^') {
                Some(n) => {
                    yes = !yes;
                    n
                }
                None => &name,
            };
            match unicode_class(name) {
                Some(class) => Ok(Some(Item::Class(class, yes))),
                None => fail("invalid character class range", &self.src[start..self.at]),
            }
        }

        fn escape(&mut self) -> Result<Node, Error> {
            for (text, edge) in [
                ("\\A", Edge::TextStart),
                ("\\z", Edge::TextEnd),
                ("\\b", Edge::Word),
                ("\\B", Edge::NotWord),
            ] {
                if self.accept(text) {
                    return Ok(Node::Edge(edge));
                }
            }
            if let Some(item) = self.class()? {
                return Ok(Node::Set(Set {
                    items: vec![item],
                    negated: false,
                    fold: self.flags.fold,
                }));
            }
            let c = self.escaped_char()?;
            Ok(self.one(c))
        }

        fn escaped_char(&mut self) -> Result<char, Error> {
            let start = self.at;
            self.at += 1;
            let Some(c) = self.next() else {
                return fail("trailing backslash at end of expression", "");
            };
            let octal = |p: &mut Self, first: u32, more: usize| {
                let mut n = first;
                for _ in 0..more {
                    let Some(d) = p.peek().and_then(|c| c.to_digit(8)) else {
                        break;
                    };
                    p.at += 1;
                    n = n * 8 + d;
                }
                char::from_u32(n)
            };
            let found = match c {
                '1'..='7' if self.peek().is_some_and(|c| ('0'..='7').contains(&c)) => {
                    octal(self, c as u32 - 48, 2)
                }
                '0' => octal(self, 0, 2),
                'x' => {
                    let digits = if self.accept("{") {
                        let end = self.rest().find('}');
                        let digits = end.map(|e| self.rest()[..e].to_string());
                        self.at += end.map_or(0, |e| e + 1);
                        digits
                    } else {
                        let digits: String = self.rest().chars().take(2).collect();
                        let good = digits.len() == 2;
                        self.at += digits.len();
                        good.then_some(digits)
                    };
                    digits
                        .filter(|d| d.chars().all(|c| c.is_ascii_hexdigit()))
                        .and_then(|d| u32::from_str_radix(&d, 16).ok())
                        .and_then(char::from_u32)
                }
                'a' => Some('\u{7}'),
                'f' => Some('\u{c}'),
                'n' => Some('\n'),
                'r' => Some('\r'),
                't' => Some('\t'),
                'v' => Some('\u{b}'),
                c if c.is_ascii() && !c.is_ascii_alphanumeric() => Some(c),
                _ => None,
            };
            match found {
                Some(c) => Ok(c),
                None => fail("invalid escape sequence", &self.src[start..self.at]),
            }
        }

        fn set(&mut self) -> Result<Node, Error> {
            let start = self.at;
            self.at += 1;
            let negated = self.accept("^");
            let mut items = vec![];
            let mut first = true;
            loop {
                if self.rest().is_empty() {
                    return fail("missing closing ]", &self.src[start..]);
                }
                if !first && self.accept("]") {
                    break;
                }
                // A - is plain only at either end.
                if self.rest().starts_with('-') && !first {
                    let next = self.rest()[1..].chars().next();
                    if next.is_some_and(|c| c != ']') {
                        let len = 1 + next.map_or(0, char::len_utf8);
                        return fail("invalid character class range", &self.rest()[..len]);
                    }
                }
                first = false;
                if self.rest().starts_with("[:")
                    && let Some(end) = self.rest().find(":]")
                {
                    let text = self.rest()[..end + 2].to_string();
                    let name = &text[2..end];
                    let (name, yes) = match name.strip_prefix('^') {
                        Some(n) => (n, false),
                        None => (name, true),
                    };
                    let Some(class) = ascii_class(name) else {
                        return fail("invalid character class range", &text);
                    };
                    self.at += end + 2;
                    items.push(Item::Class(class, yes));
                    continue;
                }
                if let Some(item) = self.class()? {
                    items.push(item);
                    continue;
                }
                let from = self.at;
                let low = self.set_char(start)?;
                let mut high = low;
                if self.rest().starts_with('-')
                    && !self.rest().starts_with("-]")
                    && self.rest().len() > 1
                {
                    self.at += 1;
                    high = self.set_char(start)?;
                    if high < low {
                        let text = &self.src[from..self.at];
                        return fail("invalid character class range", text);
                    }
                }
                items.push(Item::Range(low, high));
            }
            Ok(Node::Set(Set {
                items,
                negated,
                fold: self.flags.fold,
            }))
        }

        fn set_char(&mut self, start: usize) -> Result<char, Error> {
            if self.rest().starts_with('\\') {
                return self.escaped_char();
            }
            match self.next() {
                Some(c) => Ok(c),
                None => fail("missing closing ]", &self.src[start..]),
            }
        }
    }

    fn word_at(text: &[char], i: usize) -> bool {
        text.get(i).copied().is_some_and(word)
    }

    impl Regex {
        pub fn new(src: &str) -> Result<Regex, Error> {
            let mut p = Parser {
                src,
                at: 0,
                flags: Flags::default(),
                names: vec![],
            };
            let node = p.alternatives(0)?;
            if p.at < src.len() {
                return fail("unexpected )", src);
            }
            let mut re = Regex {
                steps: vec![],
                names: p.names,
            };
            re.build(&node);
            re.steps.push(Step::Done);
            if re.steps.len() > 1 << 18 {
                return fail("expression too large", src);
            }
            Ok(re)
        }

        fn fork(&mut self) -> usize {
            self.steps.push(Step::Fork(0, 0));
            self.steps.len() - 1
        }

        /// Points a fork at the loop body and past it.
        fn aim(&mut self, at: usize, body: usize, past: usize, greedy: bool) {
            self.steps[at] = if greedy {
                Step::Fork(body, past)
            } else {
                Step::Fork(past, body)
            };
        }

        fn build(&mut self, node: &Node) {
            if self.steps.len() > 1 << 18 {
                return;
            }
            match node {
                Node::Empty => {}
                Node::Set(s) => self.steps.push(Step::Set(s.clone())),
                Node::Edge(e) => self.steps.push(Step::Edge(*e)),
                Node::Group(n, node) => {
                    self.steps.push(Step::Save(2 * n));
                    self.build(node);
                    self.steps.push(Step::Save(2 * n + 1));
                }
                Node::All(all) => all.iter().for_each(|n| self.build(n)),
                Node::Any(ways) => {
                    let mut ends = vec![];
                    for (i, way) in ways.iter().enumerate() {
                        if i + 1 == ways.len() {
                            self.build(way);
                            break;
                        }
                        let fork = self.fork();
                        self.build(way);
                        ends.push(self.steps.len());
                        self.steps.push(Step::Jump(0));
                        self.aim(fork, fork + 1, self.steps.len(), true);
                    }
                    let past = self.steps.len();
                    for e in ends {
                        self.steps[e] = Step::Jump(past);
                    }
                }
                Node::Repeat(node, least, most, greedy) => {
                    for _ in 0..*least {
                        self.build(node);
                    }
                    let Some(most) = most else {
                        let fork = self.fork();
                        self.build(node);
                        self.steps.push(Step::Jump(fork));
                        self.aim(fork, fork + 1, self.steps.len(), *greedy);
                        return;
                    };
                    let mut forks = vec![];
                    for _ in *least..*most {
                        forks.push(self.fork());
                        self.build(node);
                    }
                    let past = self.steps.len();
                    for f in forks {
                        self.aim(f, f + 1, past, *greedy);
                    }
                }
            }
        }

        fn holds(e: Edge, text: &[char], i: usize) -> bool {
            let boundary = || (i > 0 && word_at(text, i - 1)) != word_at(text, i);
            match e {
                Edge::TextStart => i == 0,
                Edge::TextEnd => i == text.len(),
                Edge::LineStart => i == 0 || text[i - 1] == '\n',
                Edge::LineEnd => i == text.len() || text[i] == '\n',
                Edge::Word => boundary(),
                Edge::NotWord => !boundary(),
            }
        }

        /// The first match that starts at or after `from`: its groups, the whole match first.
        pub fn find(&self, text: &[char], from: usize) -> Option<Vec<Span>> {
            self.search(text, from, text.len())
        }

        fn search(&self, text: &[char], from: usize, last: usize) -> Option<Vec<Span>> {
            // No state is tried twice at one position: it failed the first time.
            let width = self.steps.len();
            let mut tried = vec![0u64; (width * (text.len() - from + 1)).div_ceil(64)];
            let mut slots = vec![usize::MAX; 2 * (self.names.len() + 1)];
            enum Job {
                Go(usize, usize),
                Undo(usize, usize),
            }
            let mut jobs = vec![];
            for start in from..=last {
                jobs.push(Job::Go(0, start));
                while let Some(job) = jobs.pop() {
                    let (mut pc, mut i) = match job {
                        Job::Go(pc, i) => (pc, i),
                        Job::Undo(slot, old) => {
                            slots[slot] = old;
                            continue;
                        }
                    };
                    loop {
                        let bit = (i - from) * width + pc;
                        if tried[bit / 64] >> (bit % 64) & 1 == 1 {
                            break;
                        }
                        tried[bit / 64] |= 1 << (bit % 64);
                        match &self.steps[pc] {
                            Step::Set(s) => match text.get(i) {
                                Some(c) if s.has(*c) => (pc, i) = (pc + 1, i + 1),
                                _ => break,
                            },
                            Step::Edge(e) if Self::holds(*e, text, i) => pc += 1,
                            Step::Edge(_) => break,
                            Step::Fork(a, b) => {
                                jobs.push(Job::Go(*b, i));
                                pc = *a;
                            }
                            Step::Jump(to) => pc = *to,
                            Step::Save(slot) => {
                                jobs.push(Job::Undo(*slot, slots[*slot]));
                                slots[*slot] = i;
                                pc += 1;
                            }
                            Step::Done => {
                                (slots[0], slots[1]) = (start, i);
                                let span = |s: &[usize]| {
                                    (s[1] != usize::MAX && s[0] != usize::MAX).then(|| (s[0], s[1]))
                                };
                                return Some(slots.chunks(2).map(span).collect());
                            }
                        }
                    }
                }
            }
            None
        }

        /// The first match or all of them. As in jq, an empty match right after another counts.
        pub fn find_all(&self, text: &[char], once: bool) -> Vec<Vec<Span>> {
            let whole = |m: &Vec<Span>| m[0].unwrap_or_default();
            let mut found: Vec<Vec<Span>> = vec![];
            let mut at = 0;
            let mut last_end = None;
            while at <= text.len() {
                let Some(m) = self.find(text, at) else { break };
                let (start, end) = whole(&m);
                let empty_again = end == at && Some(start) == last_end;
                at = if end == at { at + 1 } else { end };
                last_end = Some(end);
                if !empty_again {
                    found.push(m);
                    if once {
                        return found;
                    }
                }
            }
            let mut out: Vec<Vec<Span>> = vec![];
            for i in 0..found.len() {
                let (start, end) = whole(&found[i]);
                out.push(found[i].clone());
                let next = found.get(i + 1).map(whole);
                if start == end || next.is_some_and(|n| n.0 == end) {
                    continue;
                }
                if let Some(m) = self.search(text, end, end)
                    && whole(&m) == (end, end)
                {
                    out.push(m);
                }
            }
            out
        }
    }
}

/// Times: gojq's functions, with the formats of itchyny/timefmt-go v0.1.9 (MIT; see NOTICE).
pub mod clock {
    use super::{Answer, Arr, Float, Int, Num, Str, Val, arr, failed, library_text};
    use super::{quoted, refuse, refuse1};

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
    fn local_zone(unix: i64) -> (i64, String) {
        let text = library_text(&format!("{unix} | strflocaltime(\"%::z %Z\")"));
        let text = text.unwrap_or_default();
        let (offset, zone) = text
            .trim_matches('"')
            .split_once(' ')
            .unwrap_or(("", "UTC"));
        let mut secs = 0;
        for part in offset.trim_start_matches(['+', '-']).split(':') {
            secs = secs * 60 + part.parse::<i64>().unwrap_or(0);
        }
        if offset.starts_with('-') {
            secs = -secs;
        }
        (secs, zone.into())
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
            "gmtime" | "localtime" => match v.num().map(Num::float) {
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
}
