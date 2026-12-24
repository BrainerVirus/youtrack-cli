//! The lexer and parser of gojq, whose errors name the token that no query continues with.

use super::value::Val::{self, Bool, Null};
use super::value::{negate, obj, parse_number};

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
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

pub const KEYWORDS: &str = " or and module import include def as label break null true false if then elif else end try catch reduce foreach ";

/// The lexer of gojq, with the position and text its parse errors name. `token` keeps its old text
/// for some tokens, as there.
pub struct Lexer<'a> {
    pub src: &'a str,
    pub b: &'a [u8],
    pub at: usize,
    pub token: String,
    pub in_string: bool,
}

pub fn ident(c: u8, tail: bool) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || (tail && c.is_ascii_digit())
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Lexer<'a> {
        Lexer {
            src,
            b: src.as_bytes(),
            at: 0,
            token: String::new(),
            in_string: false,
        }
    }

    pub fn peek(&self) -> u8 {
        self.b.get(self.at).copied().unwrap_or(0)
    }

    pub fn take(&mut self, from: usize) -> String {
        self.token = self.src.get(from..self.at).unwrap_or_default().into();
        self.token.clone()
    }

    /// Skips blanks and comments; None at the end.
    pub fn skip(&mut self) -> Option<u8> {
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

    pub fn scan_ident(&mut self) {
        while ident(self.peek(), true) {
            self.at += 1;
        }
    }

    /// Also takes "::name"; says whether it did.
    pub fn scan_module(&mut self) -> bool {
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
    pub fn scan_number(&mut self, mut fraction: bool) -> bool {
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

    pub fn lex(&mut self) -> Tok {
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

    pub fn op(&mut self, start: usize, len: usize, op: &'static str) -> Tok {
        self.at = start + len;
        self.take(start);
        Tok::Op(op)
    }

    pub fn string(&mut self, start: usize) -> Tok {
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
pub fn valid_number(s: &str) -> bool {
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
pub struct Query {
    pub defs: Vec<Def>,
    pub body: Body,
}

#[derive(Clone, Debug, Default)]
pub enum Body {
    #[default]
    Missing,
    Term(Box<Term>),
    Op(&'static str, Box<Query>, Box<Query>),
    Bind(Box<Query>, Vec<Pattern>, Box<Query>),
}

#[derive(Clone, Debug)]
pub struct Def {
    pub name: String,
    pub params: Vec<String>,
    pub body: Query,
}

#[derive(Clone, Debug)]
pub struct Term {
    pub kind: Kind,
    pub suffixes: Vec<Suffix>,
}

#[derive(Clone, Debug)]
pub enum Kind {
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
pub enum Text {
    Plain(String),
    Parts(Vec<Query>),
}

#[derive(Clone, Debug)]
pub enum Index {
    Name(String),
    Text(Text),
    At(Query),
    Slice(Option<Query>, Option<Query>),
}

#[derive(Clone, Debug)]
pub enum Suffix {
    Index(Index),
    Iter,
    Optional,
}

#[derive(Clone, Debug)]
pub enum Key {
    Name(String),
    Text(Text),
    Query(Query),
}

#[derive(Clone, Debug)]
pub enum Pattern {
    Var(String),
    Array(Vec<Pattern>),
    Object(Vec<(Key, Option<Pattern>)>),
}

pub fn term(kind: Kind) -> Query {
    Query {
        defs: vec![],
        body: Body::Term(Box::new(Term {
            kind,
            suffixes: vec![],
        })),
    }
}

pub fn binary(op: &'static str, l: Query, r: Query) -> Query {
    Query {
        defs: vec![],
        body: Body::Op(op, Box::new(l), Box::new(r)),
    }
}

/// A module directive: gojq as gh uses it can load none.
pub struct Parsed {
    pub query: Query,
    pub import: Option<String>,
}

pub struct SyntaxError {
    /// Just after the token.
    pub offset: usize,
    pub token: String,
    pub msg: String,
}

pub type Parse<T> = std::result::Result<T, SyntaxError>;

pub struct Parser<'a> {
    pub lexer: Lexer<'a>,
    pub ahead: Option<Tok>,
}

/// Binding strength of a binary operator, and whether it is right-associative or not associative.
pub fn strength(t: &Tok) -> Option<(u8, char, &'static str)> {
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
    pub fn new(src: &'a str) -> Parser<'a> {
        Parser {
            lexer: Lexer::new(src),
            ahead: None,
        }
    }

    pub fn peek(&mut self) -> &Tok {
        let lexer = &mut self.lexer;
        self.ahead.get_or_insert_with(|| lexer.lex())
    }

    pub fn next(&mut self) -> Tok {
        self.peek();
        self.ahead.take().unwrap_or(Tok::End)
    }

    /// The error for the token ahead, which nothing accepts.
    pub fn unexpected<T>(&mut self) -> Parse<T> {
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

    pub fn is(&mut self, c: u8) -> bool {
        *self.peek() == Tok::Char(c)
    }

    pub fn accept(&mut self, c: u8) -> bool {
        let yes = self.is(c);
        if yes {
            self.ahead = None;
        }
        yes
    }

    pub fn expect(&mut self, c: u8) -> Parse<()> {
        if self.accept(c) {
            Ok(())
        } else {
            self.unexpected()
        }
    }

    pub fn word(&mut self, word: &str) -> bool {
        let yes = matches!(self.peek(), Tok::Keyword(k) if k == word);
        if yes {
            self.ahead = None;
        }
        yes
    }

    pub fn expect_word(&mut self, word: &str) -> Parse<()> {
        if self.word(word) {
            Ok(())
        } else {
            self.unexpected()
        }
    }

    pub fn var(&mut self) -> Parse<String> {
        match self.peek().clone() {
            Tok::Var(v) => {
                self.ahead = None;
                Ok(v)
            }
            _ => self.unexpected(),
        }
    }

    pub fn name_or_var(&mut self) -> Parse<String> {
        match self.peek().clone() {
            Tok::Var(v) | Tok::Ident(v) => {
                self.ahead = None;
                Ok(v)
            }
            _ => self.unexpected(),
        }
    }

    pub fn plain_text(&mut self) -> Parse<String> {
        match self.peek().clone() {
            Tok::Text(v) => {
                self.ahead = None;
                Ok(v)
            }
            _ => self.unexpected(),
        }
    }

    pub fn program(mut self) -> Parse<Parsed> {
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

    pub fn constant_object(&mut self) -> Parse<()> {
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

    pub fn constant(&mut self) -> Parse<()> {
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
    pub fn def(&mut self) -> Parse<Def> {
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

    pub fn query(&mut self) -> Parse<Query> {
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
    pub fn operand(&mut self) -> Parse<Query> {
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

    pub fn expr(&mut self, least: u8) -> Parse<Query> {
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

    pub fn patterns(&mut self) -> Parse<Vec<Pattern>> {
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

    pub fn pattern(&mut self) -> Parse<Pattern> {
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
    pub fn key(&mut self) -> Parse<Key> {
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
    pub fn text(&mut self) -> Parse<Option<Text>> {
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
    pub fn suffix(&mut self) -> Parse<Suffix> {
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

    pub fn term(&mut self) -> Parse<Term> {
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
    pub fn plain_term(&mut self) -> Parse<Kind> {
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

    pub fn term_query(&mut self) -> Parse<Query> {
        Ok(Query {
            defs: vec![],
            body: Body::Term(Box::new(self.term()?)),
        })
    }

    /// After "{".
    pub fn object(&mut self) -> Parse<Vec<(Key, Option<Query>)>> {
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

    pub fn object_value(&mut self) -> Parse<Query> {
        let left = self.expr(0)?;
        if self.accept(b'|') {
            return Ok(binary("|", left, self.object_value()?));
        }
        Ok(left)
    }
}

impl Query {
    /// The constant a key query stands for: a number or a plain string.
    pub fn constant(&self) -> Option<Val> {
        match &self.body {
            Body::Term(t) if t.suffixes.is_empty() => t.kind.constant(),
            _ => None,
        }
    }

    /// The path of an assignment such as .a[0].b = f.
    pub fn constant_path(&self, path: &mut Vec<Val>) -> bool {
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
    pub fn constant(&self) -> Option<Val> {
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
    pub fn constant(&self) -> Option<Val> {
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
