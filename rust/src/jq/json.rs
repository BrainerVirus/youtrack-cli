//! JSON as Go's encoding/json reads and writes it, and go-gh's indented and colored form.

use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use crate::fault::quoted;

use super::value::Val::{self, Arr, Bool, Float, Lit, Null, Obj, Str};
use super::value::{arr, raw_byte};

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
    pub text: &'a [u8],
    pub at: usize,
}

pub const END: &str = "unexpected end of JSON input";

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

    pub fn bad<T>(&self, c: u8, context: &str) -> std::result::Result<T, String> {
        let shown = match c {
            b'\'' => r"'\''".into(),
            b'"' => "'\"'".into(),
            c if c < 0x80 => format!("'{}'", quoted(&(c as char).to_string()).trim_matches('"')),
            c => {
                // The whole character, unless it is not valid UTF-8.
                let from = &self.text[self.at.min(self.text.len())..];
                let start = (0..4).find_map(|back| {
                    let from = &self.text[self.at.checked_sub(back)?..];
                    (from.first() == Some(&c)).then_some(from)
                });
                let part = start.unwrap_or(from);
                let first = part.utf8_chunks().next().map_or("", |k| k.valid());
                match first.chars().next() {
                    // A byte order mark is the one that is met: Go escapes what cannot be seen.
                    Some('\u{FEFF}') => r"'\ufeff'".into(),
                    Some(c) => format!("'{c}'"),
                    None => format!("'\\x{c:02x}'"),
                }
            }
        };
        Err(format!("invalid character {shown} {context}"))
    }

    pub fn next(&mut self) -> std::result::Result<u8, String> {
        let c = self.text.get(self.at).copied().ok_or(END)?;
        self.at += 1;
        Ok(c)
    }

    pub fn value(&mut self, depth: usize) -> std::result::Result<Json, String> {
        let c = self.peek().ok_or(END)?;
        if depth >= 10_000 && matches!(c, b'{' | b'[') {
            return Err("exceeded max depth".into());
        }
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

    pub fn literal(&mut self, word: &str, v: Json) -> std::result::Result<Json, String> {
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

    pub fn digits(&mut self) {
        while self.text.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
    }

    pub fn number(&mut self) -> std::result::Result<Json, String> {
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
                return self.bad(c, "in numeric literal");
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
                return self.bad(c, "in numeric literal");
            }
            self.digits();
        }
        let text = String::from_utf8_lossy(&self.text[start..self.at]);
        Ok(Json::Num(text.into_owned()))
    }

    fn bad_escape<T>(&self, start: usize) -> std::result::Result<T, String> {
        let len = if self.text.get(start + 1) == Some(&b'u') {
            6
        } else {
            2
        };
        let shown = &self.text[start..self.text.len().min(start + len)];
        let shown = String::from_utf8_lossy(shown);
        Err(format!("invalid escape sequence `{shown}` in string"))
    }

    fn hex4(&mut self) -> std::result::Result<u32, String> {
        let start = self.at - 2;
        let mut n = 0;
        for _ in 0..4 {
            match (self.next()? as char).to_digit(16) {
                Some(d) => n = n * 16 + d,
                None => return self.bad_escape(start),
            }
        }
        Ok(n)
    }

    pub fn string(&mut self) -> std::result::Result<String, String> {
        self.at += 1;
        // Most strings have no escape and are copied once.
        let rest = &self.text[self.at..];
        let plain = rest
            .iter()
            .position(|b| matches!(b, b'"' | b'\\') || *b < 0x20)
            .unwrap_or(rest.len());
        if rest.get(plain) == Some(&b'"') {
            self.at += plain + 1;
            return Ok(String::from_utf8_lossy(&rest[..plain]).into_owned());
        }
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
                    _ => return self.bad_escape(self.at - 2),
                },
                c if c < 0x20 => return self.bad(c, "in string"),
                c => out.push(c),
            }
        }
    }
}

/// A number no float can hold, and where it is.
struct TooLarge {
    number: String,
    path: String,
    /// Whether it is the value of an object's key.
    field: bool,
}

type Built = std::result::Result<Val, TooLarge>;

/// The object keys seen so far: a list repeats them in every item.
type Keys = HashSet<Rc<str>>;

impl TooLarge {
    fn within(mut self, step: &str, field: bool) -> TooLarge {
        self.field = if self.path.is_empty() {
            // Go takes a key of digits for the index of a list.
            field && !(!step.is_empty() && step.bytes().all(|b| b.is_ascii_digit()))
        } else {
            self.field
        };
        self.path.insert_str(0, &format!(".{step}"));
        self
    }
}

impl Json {
    /// As Go's json.Unmarshal gives it: every number a float.
    pub fn decode(self) -> std::result::Result<Val, String> {
        let float = |n: &str| match n.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(Float(f)),
            _ => Err(TooLarge {
                number: n.into(),
                path: String::new(),
                field: false,
            }),
        };
        self.build(&float, &mut Keys::new()).map_err(|e| {
            let place = match e.path.as_str() {
                "" => "Go value".into(),
                path if e.field => format!("Go struct field {path}"),
                path => path.into(),
            };
            let n = e.number;
            format!("json: cannot unmarshal number {n} into {place} of type float64")
        })
    }

    /// As fromjson gives it: numbers keep their text.
    pub fn literal(self) -> std::result::Result<Val, String> {
        self.build(&|n| Ok(Lit(n.into())), &mut Keys::new())
            .map_err(|e| e.number)
    }

    fn build(self, num: &dyn Fn(&str) -> Built, keys: &mut Keys) -> Built {
        Ok(match self {
            Json::Null => Null,
            Json::Bool(b) => Bool(b),
            Json::Num(n) => num(&n)?,
            Json::Str(s) => s.into(),
            Json::Arr(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (i, v) in items.into_iter().enumerate() {
                    let v = v
                        .build(num, keys)
                        .map_err(|e| e.within(&i.to_string(), false));
                    out.push(v?);
                }
                arr(out)
            }
            Json::Obj(entries) => {
                let mut m = BTreeMap::new();
                for (k, v) in entries {
                    let v = v.build(num, keys).map_err(|e| e.within(&k, true))?;
                    let key = match keys.get(k.as_str()) {
                        Some(key) => key.clone(),
                        None => {
                            let key: Rc<str> = k.into();
                            keys.insert(key.clone());
                            key
                        }
                    };
                    m.insert(key, v);
                }
                Obj(Rc::new(m))
            }
        })
    }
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
            c if raw_byte(c).is_some() => match how {
                Escape::Jq => out.push_str("\\ufffd"),
                _ => out.push('\u{FFFD}'),
            },
            c => out.push(c),
        }
    }
    out.push('"');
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
