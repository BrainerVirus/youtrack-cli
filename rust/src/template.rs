//! --template: Go templates with gh's functions.
//!
//! The lexer, the parser and the evaluation rules are ported from Go 1.27's text/template
//! (Copyright (c) 2009 The Go Authors, BSD-3-Clause), the functions from go-gh's pkg/template
//! (Copyright (c) 2021 GitHub Inc., MIT); see NOTICE. The data is always decoded JSON, which leaves
//! out Go's structs, methods and channels.

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::fault::{Fault, Result, quoted};
use crate::http::now_ms;
use crate::jq::{
    DAYS, MONTHS, Reader, Regex, Time, Value, days, deep, local_zone, plain, to_bytes,
};
use crate::jq::{decimal, shortest};
use crate::output::{Io, column_widths, display_width, print, truncate};
use crate::unicode;

use Value::{Arr, Bool, Float, Int, Null, Obj, Str};

type Outcome<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Error,
    Bool,
    Char,
    Rune,
    Complex,
    Assign,
    Declare,
    End,
    Field,
    Identifier,
    LeftDelim,
    LeftParen,
    Number,
    Pipe,
    RawString,
    RightDelim,
    RightParen,
    Space,
    String,
    Text,
    Variable,
    Dot,
    Nil,
    Keyword,
}

#[derive(Clone, Debug)]
struct Token {
    kind: Kind,
    pos: usize,
    text: String,
    line: usize,
}

impl Token {
    fn is(&self, word: &str) -> bool {
        self.kind == Kind::Keyword && self.text == word
    }

    /// As error messages show it.
    fn shown(&self) -> String {
        match self.kind {
            Kind::End => "EOF".into(),
            Kind::Error => self.text.clone(),
            Kind::Keyword | Kind::Dot | Kind::Nil => format!("<{}>", self.text),
            _ if self.text.len() > 10 => {
                let start: String = self.text.chars().take(10).collect();
                format!("{}...", quoted(&start))
            }
            _ => quoted(&self.text),
        }
    }
}

const BLANK: [char; 4] = [' ', '\t', '\r', '\n'];

fn word_char(c: char) -> bool {
    c == '_' || unicode::letter(c) || unicode::digit(c)
}

/// Go's %#U.
fn code_point(c: Option<char>) -> String {
    match c {
        Some(c) if c.is_control() => format!("U+{:04X}", c as u32),
        Some(c) => format!("U+{:04X} '{c}'", c as u32),
        None => "U+FFFFFFFFFFFFFFFF".into(),
    }
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    start: usize,
    inside: bool,
    parens: usize,
    failed: bool,
}

impl Lexer<'_> {
    fn rest(&self) -> &str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn accept(&mut self, set: &str) -> bool {
        let yes = self.peek().is_some_and(|c| set.contains(c));
        if yes {
            self.pos += 1;
        }
        yes
    }

    fn line_at(&self, pos: usize) -> usize {
        1 + self.src[..pos].matches('\n').count()
    }

    fn emit(&mut self, kind: Kind) -> Token {
        let t = Token {
            kind,
            pos: self.start,
            text: self.src[self.start..self.pos].into(),
            line: self.line_at(self.start),
        };
        self.start = self.pos;
        t
    }

    fn fail(&mut self, text: impl Into<String>) -> Token {
        self.failed = true;
        Token {
            kind: Kind::Error,
            pos: self.start,
            text: text.into(),
            line: self.line_at(self.start),
        }
    }

    /// Whether a right delimiter is next, and whether it trims the text after it.
    fn at_end(&self) -> Option<bool> {
        let rest = self.rest();
        if rest.starts_with(BLANK) && rest[1..].starts_with("-}}") {
            return Some(true);
        }
        rest.starts_with("}}").then_some(false)
    }

    fn next(&mut self) -> Token {
        if self.failed {
            return self.emit_end();
        }
        if self.inside {
            return self.action();
        }
        loop {
            let Some(at) = self.rest().find("{{") else {
                if self.pos == self.src.len() {
                    return self.emit_end();
                }
                self.pos = self.src.len();
                return self.emit(Kind::Text);
            };
            if at > 0 {
                let after = self.pos + at;
                let text = &self.src[self.start..after];
                let tail = &self.src[after + 2..];
                let trims = tail.starts_with('-') && tail[1..].starts_with(BLANK);
                let kept = if trims {
                    text.trim_end_matches(BLANK).len()
                } else {
                    text.len()
                };
                self.pos = self.start + kept;
                let t = self.emit(Kind::Text);
                (self.pos, self.start) = (after, after);
                if kept > 0 {
                    return t;
                }
            }
            let tail = &self.src[self.pos + 2..];
            let marker = if tail.starts_with('-') && tail[1..].starts_with(BLANK) {
                2
            } else {
                0
            };
            if !tail[marker..].starts_with("/*") {
                self.pos += 2;
                let t = self.emit(Kind::LeftDelim);
                self.pos += marker;
                self.start = self.pos;
                (self.inside, self.parens) = (true, 0);
                return t;
            }
            self.pos += 2 + marker;
            self.start = self.pos;
            let Some(end) = self.rest()[2..].find("*/") else {
                return self.fail("unclosed comment");
            };
            self.pos += end + 4;
            let Some(trims) = self.at_end() else {
                return self.fail("comment ends before closing delimiter");
            };
            self.close(trims);
        }
    }

    fn emit_end(&self) -> Token {
        Token {
            kind: Kind::End,
            pos: self.pos,
            text: "EOF".into(),
            line: self.line_at(self.start),
        }
    }

    /// Moves past a right delimiter and the blanks it trims.
    fn close(&mut self, trims: bool) {
        self.pos += if trims { 4 } else { 2 };
        if trims {
            self.pos += self.rest().len() - self.rest().trim_start_matches(BLANK).len();
        }
        self.start = self.pos;
    }

    fn action(&mut self) -> Token {
        if let Some(trims) = self.at_end() {
            if self.parens > 0 {
                return self.fail("unclosed left paren");
            }
            if trims {
                self.start += 2;
            }
            let mut t = Token {
                kind: Kind::RightDelim,
                pos: self.start,
                text: "}}".into(),
                line: 0,
            };
            t.line = self.line_at(self.start);
            self.close(trims);
            self.inside = false;
            return t;
        }
        let Some(c) = self.bump() else {
            return self.fail("unclosed action");
        };
        match c {
            c if BLANK.contains(&c) => {
                while self.peek().is_some_and(|c| BLANK.contains(&c)) && self.at_end().is_none() {
                    self.pos += 1;
                }
                self.emit(Kind::Space)
            }
            '=' => self.emit(Kind::Assign),
            ':' => {
                if self.bump() != Some('=') {
                    return self.fail("expected :=");
                }
                self.emit(Kind::Declare)
            }
            '|' => self.emit(Kind::Pipe),
            '"' | '\'' => loop {
                match self.bump() {
                    Some('\\') if !matches!(self.bump(), None | Some('\n')) => {}
                    Some(q) if q == c => {
                        let string = c == '"';
                        return self.emit(if string { Kind::String } else { Kind::Rune });
                    }
                    None | Some('\n' | '\\') => {
                        return self.fail(if c == '"' {
                            "unterminated quoted string"
                        } else {
                            "unterminated character constant"
                        });
                    }
                    _ => {}
                }
            },
            '`' => match self.rest().find('`') {
                Some(end) => {
                    self.pos += end + 1;
                    self.emit(Kind::RawString)
                }
                None => self.fail("unterminated raw quoted string"),
            },
            '$' => self.name(Kind::Variable),
            '.' if !self.peek().is_some_and(|c| c.is_ascii_digit()) => {
                if self.pos == self.src.len() {
                    self.pos -= 1;
                    return self.number();
                }
                self.name(Kind::Field)
            }
            '.' | '+' | '-' | '0'..='9' => {
                self.pos -= 1;
                self.number()
            }
            c if word_char(c) => {
                while self.peek().is_some_and(word_char) {
                    self.bump();
                }
                if !self.at_terminator() {
                    let why = format!("bad character {}", code_point(self.peek()));
                    return self.fail(why);
                }
                let kind = match &self.src[self.start..self.pos] {
                    "block" | "break" | "continue" | "define" | "else" | "end" | "if" | "range"
                    | "template" | "with" => Kind::Keyword,
                    "nil" => Kind::Nil,
                    "true" | "false" => Kind::Bool,
                    _ => Kind::Identifier,
                };
                self.emit(kind)
            }
            '(' => {
                self.parens += 1;
                self.emit(Kind::LeftParen)
            }
            ')' if self.parens == 0 => self.fail("unexpected right paren"),
            ')' => {
                self.parens -= 1;
                self.emit(Kind::RightParen)
            }
            c if c.is_ascii_graphic() => self.emit(Kind::Char),
            c => self.fail(format!(
                "unrecognized character in action: {}",
                code_point(Some(c))
            )),
        }
    }

    fn at_terminator(&self) -> bool {
        match self.peek() {
            None => true,
            Some(c) => BLANK.contains(&c) || ".,|:)(".contains(c) || self.rest().starts_with("}}"),
        }
    }

    /// After "." or "$".
    fn name(&mut self, kind: Kind) -> Token {
        if self.at_terminator() {
            let alone = if kind == Kind::Field { Kind::Dot } else { kind };
            return self.emit(alone);
        }
        while self.peek().is_some_and(word_char) {
            self.bump();
        }
        if !self.at_terminator() {
            let why = format!("bad character {}", code_point(self.peek()));
            return self.fail(why);
        }
        self.emit(kind)
    }

    fn scan_number(&mut self) -> bool {
        self.accept("+-");
        let mut digits = "0123456789_";
        if self.accept("0") {
            if self.accept("xX") {
                digits = "0123456789abcdefABCDEF_";
            } else if self.accept("oO") {
                digits = "01234567_";
            } else if self.accept("bB") {
                digits = "01_";
            }
        }
        while self.accept(digits) {}
        if self.accept(".") {
            while self.accept(digits) {}
        }
        let exponent = match digits.len() {
            11 => "eE",
            23 => "pP",
            _ => "",
        };
        if self.accept(exponent) {
            self.accept("+-");
            while self.accept("0123456789_") {}
        }
        self.accept("i");
        if self.peek().is_some_and(word_char) {
            self.bump();
            return false;
        }
        true
    }

    fn number(&mut self) -> Token {
        let mut good = self.scan_number();
        let mut kind = Kind::Number;
        if good && matches!(self.peek(), Some('+' | '-')) {
            good = self.scan_number() && self.src[..self.pos].ends_with('i');
            kind = Kind::Complex;
        }
        if !good {
            let text = quoted(&self.src[self.start..self.pos]);
            return self.fail(format!("bad number syntax: {text}"));
        }
        self.emit(kind)
    }
}

/// A part of a template with its position, which errors point at.
#[derive(Debug)]
struct Node {
    pos: usize,
    part: Part,
}

#[derive(Debug)]
enum Part {
    Text(String),
    Action(Pipe),
    If(Pipe, List, Option<List>),
    With(Pipe, List, Option<List>),
    Range(Pipe, List, Option<List>),
    Template(String, Option<Pipe>),
    Break,
    Continue,
    Function(String),
    /// $x.a.b, the variable first.
    Variable(Vec<String>),
    Dot,
    Nil,
    Field(Vec<String>),
    Chain(Box<Node>, Vec<String>),
    Bool(bool),
    Number(String, Number),
    /// As written, and its value.
    String(String, String),
    Group(Pipe),
    /// One command of a pipeline.
    Command(Vec<Node>),
}

type List = Vec<Node>;

#[derive(Debug)]
struct Pipe {
    pos: usize,
    assigns: bool,
    variables: Vec<String>,
    /// All of them Part::Command.
    commands: Vec<Node>,
}

/// A constant, as an integer and as a float when it can be either.
#[derive(Clone, Copy, Debug)]
struct Number {
    int: Option<i64>,
    float: Option<f64>,
}

impl Pipe {
    fn shown(&self) -> String {
        let mut out = self.variables.join(", ");
        if !out.is_empty() {
            out += if self.assigns { " = " } else { " := " };
        }
        let commands: Vec<String> = self.commands.iter().map(Node::shown).collect();
        out + &commands.join(" | ")
    }
}

impl Node {
    fn shown(&self) -> String {
        match &self.part {
            Part::Text(s) => quoted(s),
            Part::Action(p) => format!("{{{{{}}}}}", p.shown()),
            Part::If(p, ..) => format!("{{{{if {}}}}}", p.shown()),
            Part::With(p, ..) => format!("{{{{with {}}}}}", p.shown()),
            Part::Range(p, ..) => format!("{{{{range {}}}}}", p.shown()),
            Part::Template(name, None) => format!("{{{{template {}}}}}", quoted(name)),
            Part::Template(name, Some(p)) => {
                format!("{{{{template {} {}}}}}", quoted(name), p.shown())
            }
            Part::Break => "{{break}}".into(),
            Part::Continue => "{{continue}}".into(),
            Part::Function(name) => name.clone(),
            Part::Variable(names) => names.join("."),
            Part::Dot => ".".into(),
            Part::Nil => "nil".into(),
            Part::Field(names) => format!(".{}", names.join(".")),
            Part::Chain(n, names) => {
                let own = match n.part {
                    Part::Group(_) => format!("({})", n.shown()),
                    _ => n.shown(),
                };
                format!("{own}.{}", names.join("."))
            }
            Part::Bool(b) => b.to_string(),
            Part::Number(text, _) | Part::String(text, _) => text.clone(),
            Part::Group(p) => p.shown(),
            Part::Command(args) => {
                let args: Vec<String> = args
                    .iter()
                    .map(|a| match a.part {
                        Part::Group(_) => format!("({})", a.shown()),
                        _ => a.shown(),
                    })
                    .collect();
                args.join(" ")
            }
        }
    }
}

/// What ends a list of nodes.
enum Stop {
    End,
    Else,
}

impl Stop {
    fn shown(&self) -> &'static str {
        match self {
            Stop::End => "{{end}}",
            Stop::Else => "{{else}}",
        }
    }
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    /// Read but not used, the next one last.
    ahead: Vec<Token>,
    /// The line of the token last read, which errors name.
    line: usize,
    action_line: usize,
    ranges: usize,
    depth: usize,
    variables: Vec<String>,
    templates: BTreeMap<String, List>,
}

impl Parser<'_> {
    fn fail<T>(&self, why: impl AsRef<str>) -> Outcome<T> {
        Err(format!("template: :{}: {}", self.line, why.as_ref()))
    }

    fn next(&mut self) -> Token {
        if let Some(t) = self.ahead.pop() {
            return t;
        }
        let t = self.lexer.next();
        self.line = t.line;
        t
    }

    fn peek(&mut self) -> &Token {
        if self.ahead.is_empty() {
            let t = self.next();
            self.ahead.push(t);
        }
        &self.ahead[self.ahead.len() - 1]
    }

    fn next_word(&mut self) -> Token {
        loop {
            let t = self.next();
            if t.kind != Kind::Space {
                return t;
            }
        }
    }

    fn peek_word(&mut self) -> &Token {
        let t = self.next_word();
        self.ahead.push(t);
        &self.ahead[self.ahead.len() - 1]
    }

    fn unexpected<T>(&self, t: &Token, context: &str) -> Outcome<T> {
        if t.kind != Kind::Error {
            return self.fail(format!("unexpected {} in {context}", t.shown()));
        }
        let mut extra = String::new();
        if self.action_line != 0 && self.action_line != t.line {
            extra = format!(" in action started at :{}", self.action_line);
            if t.text.ends_with(" action") {
                extra = extra[" in action".len()..].into();
            }
        }
        self.fail(t.text.clone() + &extra)
    }

    fn expect_close(&mut self, context: &str) -> Outcome<Token> {
        let t = self.next_word();
        if t.kind == Kind::RightDelim {
            Ok(t)
        } else {
            self.unexpected(&t, context)
        }
    }

    fn string(&self, t: &Token, context: &str) -> Outcome<String> {
        if !matches!(t.kind, Kind::String | Kind::RawString) {
            return self.unexpected(t, context);
        }
        unquote(&t.text).map_or_else(|| self.fail("invalid syntax"), Ok)
    }

    fn template(mut self) -> Outcome<BTreeMap<String, List>> {
        let mut list = vec![];
        while self.peek().kind != Kind::End {
            if self.peek().kind == Kind::LeftDelim {
                let open = self.next();
                let word = self.next_word();
                if word.is("define") {
                    self.define()?;
                    continue;
                }
                self.ahead.push(word);
                self.ahead.push(open);
            }
            match self.item()? {
                Ok(n) => list.push(n),
                Err(stop) => return self.fail(format!("unexpected {}", stop.shown())),
            }
        }
        self.add(String::new(), list)?;
        Ok(self.templates)
    }

    fn add(&mut self, name: String, list: List) -> Outcome<()> {
        let empty = |l: &List| {
            l.iter()
                .all(|n| matches!(&n.part, Part::Text(s) if s.trim().is_empty()))
        };
        match self.templates.get(&name) {
            Some(old) if !empty(old) => {
                if empty(&list) {
                    return Ok(());
                }
                let name = quoted(&name);
                self.fail(format!("template: multiple definition of template {name}"))
            }
            _ => {
                self.templates.insert(name, list);
                Ok(())
            }
        }
    }

    /// A list of its own: a definition or a block sees no variables from outside.
    fn body(&mut self, context: &str) -> Outcome<List> {
        let outer = std::mem::replace(&mut self.variables, vec!["$".into()]);
        let ranges = std::mem::take(&mut self.ranges);
        let action_line = std::mem::take(&mut self.action_line);
        let (list, stop) = self.list()?;
        if let Stop::Else = stop {
            return self.fail(format!("unexpected {} in {context}", stop.shown()));
        }
        (self.variables, self.ranges, self.action_line) = (outer, ranges, action_line);
        Ok(list)
    }

    fn define(&mut self) -> Outcome<()> {
        let context = "define clause";
        let t = self.next_word();
        let name = self.string(&t, context)?;
        self.expect_close(context)?;
        let list = self.body(context)?;
        self.add(name, list)
    }

    fn list(&mut self) -> Outcome<(List, Stop)> {
        let mut list = vec![];
        while self.peek_word().kind != Kind::End {
            match self.item()? {
                Ok(n) => list.push(n),
                Err(stop) => return Ok((list, stop)),
            }
        }
        self.fail("unexpected EOF")
    }

    fn item(&mut self) -> Outcome<std::result::Result<Node, Stop>> {
        let t = self.next_word();
        match t.kind {
            Kind::Text => Ok(Ok(Node {
                pos: t.pos,
                part: Part::Text(t.text),
            })),
            Kind::LeftDelim => {
                self.action_line = t.line;
                let result = self.action();
                self.action_line = 0;
                result
            }
            _ => self.unexpected(&t, "input"),
        }
    }

    fn action(&mut self) -> Outcome<std::result::Result<Node, Stop>> {
        let t = self.next_word();
        let word = if t.kind == Kind::Keyword {
            t.text.as_str()
        } else {
            ""
        };
        let part = match word {
            "break" | "continue" => {
                self.expect_close(&format!("{{{{{word}}}}}"))?;
                if self.ranges == 0 {
                    return self.fail(format!("{{{{{word}}}}} outside {{{{range}}}}"));
                }
                if word == "break" {
                    Part::Break
                } else {
                    Part::Continue
                }
            }
            "else" => {
                let next = self.peek_word();
                if !next.is("if") && !next.is("with") {
                    self.expect_close("else")?;
                }
                return Ok(Err(Stop::Else));
            }
            "end" => {
                self.expect_close("end")?;
                return Ok(Err(Stop::End));
            }
            "if" | "range" | "with" => return Ok(Ok(self.control(word)?)),
            "template" => {
                let context = "template clause";
                let name = self.next_word();
                let text = self.string(&name, context)?;
                let mut pipe = None;
                if self.peek_word().kind == Kind::RightDelim {
                    self.next();
                } else {
                    pipe = Some(self.pipeline(context, Kind::RightDelim)?);
                }
                return Ok(Ok(Node {
                    pos: name.pos,
                    part: Part::Template(text, pipe),
                }));
            }
            "block" => {
                let context = "block clause";
                let name = self.next_word();
                let text = self.string(&name, context)?;
                let pipe = self.pipeline(context, Kind::RightDelim)?;
                let list = self.body(context)?;
                self.add(text.clone(), list)?;
                return Ok(Ok(Node {
                    pos: name.pos,
                    part: Part::Template(text, Some(pipe)),
                }));
            }
            _ => {
                let pos = t.pos;
                self.ahead.push(t);
                let pipe = self.pipeline("command", Kind::RightDelim)?;
                return Ok(Ok(Node {
                    pos,
                    part: Part::Action(pipe),
                }));
            }
        };
        Ok(Ok(Node { pos: t.pos, part }))
    }

    /// After "if", "range" or "with".
    fn control(&mut self, word: &str) -> Outcome<Node> {
        let mark = self.variables.len();
        let pipe = self.pipeline(word, Kind::RightDelim)?;
        let looping = usize::from(word == "range");
        self.ranges += looping;
        let (list, stop) = self.list()?;
        self.ranges -= looping;
        let mut other = None;
        if let Stop::Else = stop {
            // {{else if}} is an if inside the else, closed by the same end.
            if word != "range" && self.peek().is(word) {
                self.next();
                other = Some(vec![self.control(word)?]);
            } else {
                let (list, stop) = self.list()?;
                if let Stop::Else = stop {
                    return self.fail(format!("expected end; found {}", stop.shown()));
                }
                other = Some(list);
            }
        }
        self.variables.truncate(mark);
        Ok(Node {
            pos: pipe.pos,
            part: match word {
                "if" => Part::If(pipe, list, other),
                "with" => Part::With(pipe, list, other),
                _ => Part::Range(pipe, list, other),
            },
        })
    }

    fn pipeline(&mut self, context: &str, end: Kind) -> Outcome<Pipe> {
        let mut pipe = Pipe {
            pos: self.peek_word().pos,
            assigns: false,
            variables: vec![],
            commands: vec![],
        };
        while self.peek_word().kind == Kind::Variable {
            let v = self.next();
            let after = self.next();
            let spaced = after.kind == Kind::Space;
            let next = if spaced {
                self.next_word()
            } else {
                after.clone()
            };
            let comma = next.kind == Kind::Char && next.text == ",";
            if matches!(next.kind, Kind::Assign | Kind::Declare) || comma {
                pipe.assigns = next.kind == Kind::Assign;
                pipe.variables.push(v.text.clone());
                self.variables.push(v.text.clone());
            }
            if comma {
                if context == "range" && pipe.variables.len() < 2 {
                    match self.peek_word().kind {
                        Kind::Variable | Kind::RightDelim | Kind::RightParen => continue,
                        _ => return self.fail("range can only initialize variables"),
                    }
                }
                return self.fail(format!("too many declarations in {context}"));
            }
            if !matches!(next.kind, Kind::Assign | Kind::Declare) {
                self.ahead.push(next);
                if spaced {
                    self.ahead.push(after);
                }
                self.ahead.push(v);
            }
            break;
        }
        loop {
            let t = self.next_word();
            if t.kind == end {
                break;
            }
            match t.kind {
                Kind::Bool
                | Kind::Rune
                | Kind::Complex
                | Kind::Dot
                | Kind::Field
                | Kind::Identifier
                | Kind::Number
                | Kind::Nil
                | Kind::RawString
                | Kind::String
                | Kind::Variable
                | Kind::LeftParen => {
                    self.ahead.push(t);
                    let command = self.command()?;
                    pipe.commands.push(command);
                }
                _ => return self.unexpected(&t, context),
            }
        }
        if pipe.commands.is_empty() {
            return self.fail(format!("missing value for {context}"));
        }
        for (i, c) in pipe.commands.iter().enumerate().skip(1) {
            if let Part::Command(args) = &c.part
                && let Some(first) = args.first()
                && matches!(
                    first.part,
                    Part::Bool(_) | Part::Dot | Part::Nil | Part::Number(..) | Part::String(..)
                )
            {
                return self.fail(format!(
                    "non executable command in pipeline stage {}",
                    i + 1
                ));
            }
        }
        Ok(pipe)
    }

    fn command(&mut self) -> Outcome<Node> {
        let pos = self.peek_word().pos;
        let mut args = vec![];
        loop {
            self.peek_word();
            if let Some(n) = self.operand()? {
                args.push(n);
            }
            let t = self.next();
            match t.kind {
                Kind::Space => continue,
                Kind::RightDelim | Kind::RightParen => self.ahead.push(t),
                Kind::Pipe => {}
                _ => return self.unexpected(&t, "operand"),
            }
            break;
        }
        if args.is_empty() {
            return self.fail("empty command");
        }
        Ok(Node {
            pos,
            part: Part::Command(args),
        })
    }

    fn operand(&mut self) -> Outcome<Option<Node>> {
        let Some(mut n) = self.term()? else {
            return Ok(None);
        };
        if self.peek().kind != Kind::Field {
            return Ok(Some(n));
        }
        let pos = self.peek().pos;
        let mut fields = vec![];
        while self.peek().kind == Kind::Field {
            fields.push(self.next().text[1..].to_string());
        }
        match &mut n.part {
            Part::Field(own) | Part::Variable(own) => {
                own.extend(fields);
                n.pos = pos;
                Ok(Some(n))
            }
            Part::Bool(_) | Part::String(..) | Part::Number(..) | Part::Nil | Part::Dot => {
                self.fail(format!("unexpected . after term {}", quoted(&n.shown())))
            }
            _ => Ok(Some(Node {
                pos,
                part: Part::Chain(Box::new(n), fields),
            })),
        }
    }

    fn term(&mut self) -> Outcome<Option<Node>> {
        let t = self.next_word();
        let part = match t.kind {
            Kind::Identifier => {
                if signature(&t.text).is_none() {
                    return self.fail(format!("function {} not defined", quoted(&t.text)));
                }
                Part::Function(t.text)
            }
            Kind::Dot => Part::Dot,
            Kind::Nil => Part::Nil,
            Kind::Variable => {
                if !self.variables.contains(&t.text) {
                    return self.fail(format!("undefined variable {}", quoted(&t.text)));
                }
                Part::Variable(vec![t.text])
            }
            Kind::Field => Part::Field(vec![t.text[1..].into()]),
            Kind::Bool => Part::Bool(t.text == "true"),
            Kind::Rune => match unquote(&t.text) {
                Some(s) if s.chars().count() == 1 => {
                    let n = s.chars().next().map_or(0, |c| i64::from(c as u32));
                    let number = Number {
                        int: Some(n),
                        float: None,
                    };
                    Part::Number(t.text, number)
                }
                _ => return self.fail(format!("malformed character constant: {}", t.text)),
            },
            Kind::Complex => return self.fail("complex numbers are not supported"),
            Kind::Number => match number(&t.text) {
                Some(n) => Part::Number(t.text, n),
                None => {
                    let digits = t.text.trim_start_matches(['+', '-']);
                    let digit = |b: u8| b.is_ascii_digit() || b == b'_';
                    let long = !digits.is_empty() && digits.bytes().all(digit);
                    let why = if long {
                        "integer overflow"
                    } else {
                        "illegal number syntax"
                    };
                    return self.fail(format!("{why}: {}", quoted(&t.text)));
                }
            },
            Kind::LeftParen => {
                if self.depth >= 10_000 {
                    return self.fail("max expression depth exceeded");
                }
                self.depth += 1;
                let pipe = self.pipeline("parenthesized pipeline", Kind::RightParen)?;
                self.depth -= 1;
                return Ok(Some(Node {
                    pos: pipe.pos,
                    part: Part::Group(pipe),
                }));
            }
            Kind::String | Kind::RawString => match unquote(&t.text) {
                Some(s) => Part::String(t.text, s),
                None => return self.fail("invalid syntax"),
            },
            _ => {
                self.ahead.push(t);
                return Ok(None);
            }
        };
        Ok(Some(Node { pos: t.pos, part }))
    }
}

/// Go's strconv.Unquote for the three kinds of quotes.
fn unquote(s: &str) -> Option<String> {
    let quote = s.chars().next()?;
    let inside = s.get(1..s.len().checked_sub(1)?)?;
    if quote == '`' {
        return Some(inside.replace('\r', ""));
    }
    let mut out: Vec<u8> = vec![];
    let mut chars = inside.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.extend(c.encode_utf8(&mut [0; 4]).as_bytes());
            continue;
        }
        let digits = |chars: &mut std::str::Chars, first: &str, n: usize, base| {
            let text: String = first.chars().chain(chars.by_ref().take(n)).collect();
            (text.len() == n + first.len())
                .then(|| u32::from_str_radix(&text, base).ok())
                .flatten()
        };
        let simple = match chars.next()? {
            'a' => 7,
            'b' => 8,
            'f' => 12,
            'n' => 10,
            'r' => 13,
            't' => 9,
            'v' => 11,
            '\\' => b'\\',
            c @ ('"' | '\'') if c == quote => c as u8,
            'x' => digits(&mut chars, "", 2, 16)? as u8,
            c @ '0'..='7' => u8::try_from(digits(&mut chars, &c.to_string(), 2, 8)?).ok()?,
            c @ ('u' | 'U') => {
                let n = digits(&mut chars, "", if c == 'u' { 4 } else { 8 }, 16)?;
                out.extend(char::from_u32(n)?.encode_utf8(&mut [0; 4]).as_bytes());
                continue;
            }
            _ => return None,
        };
        out.push(simple);
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// A Go number constant; an integer may be written as a float, such as 1e3.
fn number(text: &str) -> Option<Number> {
    let (sign, digits) = match text.strip_prefix(['+', '-']) {
        Some(d) => (if text.starts_with('-') { "-" } else { "" }, d),
        None => ("", text),
    };
    let plain = digits.replace('_', "");
    let lower = plain.to_ascii_lowercase();
    let based = |prefix: &str, base| {
        lower
            .strip_prefix(prefix)
            .map(|d| i64::from_str_radix(&format!("{sign}{d}"), base).ok())
    };
    let prefixed = based("0x", 16).or(based("0o", 8)).or(based("0b", 2));
    if let Some(int) = prefixed {
        return int.map(|n| Number {
            int: Some(n),
            float: Some(n as f64),
        });
    }
    let octal =
        lower.len() > 1 && lower.starts_with('0') && lower.bytes().all(|b| b.is_ascii_digit());
    let int = i64::from_str_radix(&format!("{sign}{lower}"), if octal { 8 } else { 10 }).ok();
    let float = format!("{sign}{lower}").parse::<f64>().ok();
    let float = float
        .filter(|f| f.is_finite() && lower.starts_with(|c: char| c.is_ascii_digit() || c == '.'));
    let int = int.or(float
        .filter(|f| f.fract() == 0.0 && f.abs() < 9.2e18)
        .map(|f| f as i64));
    // Digits alone must fit in 64 bits, if only without a sign.
    let digits = lower.bytes().all(|b| b.is_ascii_digit());
    if int.is_none() && digits && (sign == "-" || lower.parse::<u64>().is_err()) {
        return None;
    }
    (int.is_some() || float.is_some()).then_some(Number { int, float })
}

/// A value as Go's reflection sees it.
#[derive(Clone, Debug)]
enum Seen {
    /// No value, such as a missing key.
    Nothing,
    Plain(Value),
    /// Inside an interface{}, as every item of a list or a map is. Null is a nil interface.
    Boxed(Value),
    /// A byte of a string.
    Byte(u8),
}

use Seen::{Boxed, Byte, Nothing, Plain};

fn type_name(v: &Value) -> &'static str {
    match v {
        Null => "interface {}",
        Bool(_) => "bool",
        Int(_) => "int",
        Str(_) => "string",
        Arr(_) => "[]interface {}",
        Obj(_) => "map[string]interface {}",
        _ => "float64",
    }
}

impl Seen {
    fn type_name(&self) -> &'static str {
        match self {
            Nothing => "nil",
            Plain(v) => type_name(v),
            Boxed(_) => "interface {}",
            Byte(_) => "uint8",
        }
    }

    /// Out of its interface.
    fn open(self) -> Seen {
        match self {
            Boxed(Null) => Nothing,
            Boxed(v) => Plain(v),
            v => v,
        }
    }

    fn truth(&self) -> bool {
        match self {
            Nothing => false,
            Byte(b) => *b != 0,
            Plain(v) | Boxed(v) => match v {
                Null => false,
                Bool(b) => *b,
                Int(n) => *n != 0,
                Float(f) => *f != 0.0,
                Str(s) => !s.is_empty(),
                Arr(a) => !a.is_empty(),
                Obj(m) => !m.is_empty(),
                _ => true,
            },
        }
    }

    /// The value for a parameter of type interface{}.
    fn any(&self) -> Value {
        match self {
            Nothing => Null,
            Plain(v) | Boxed(v) => v.clone(),
            Byte(b) => Int((*b).into()),
        }
    }
}

/// strconv's 'g' format with the shortest digits, as fmt prints a float.
fn go_float(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "+Inf" } else { "-Inf" }.into();
    }
    let text = shortest(f);
    let (digits, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let n: i32 = exponent.parse().unwrap_or(0);
    if f == 0.0 || (-4..6).contains(&n) {
        return decimal(f);
    }
    let sign = if n < 0 { '-' } else { '+' };
    format!("{digits}e{sign}{:02}", n.abs())
}

/// As fmt prints a value with %v.
fn show(out: &mut Vec<u8>, v: &Value) {
    match v {
        Null => out.extend(b"<nil>"),
        Bool(b) => out.extend(b.to_string().as_bytes()),
        Int(n) => out.extend(n.to_string().as_bytes()),
        Float(f) => out.extend(go_float(*f).as_bytes()),
        Str(s) => out.extend(to_bytes(s)),
        Arr(items) => {
            out.push(b'[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                show(out, v);
            }
            out.push(b']');
        }
        Obj(m) => {
            out.extend(b"map[");
            for (i, (k, v)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                out.extend(k.as_bytes());
                out.push(b':');
                show(out, v);
            }
            out.push(b']');
        }
        _ => {}
    }
}

fn shown(v: &Value) -> String {
    let mut out = vec![];
    show(&mut out, v);
    String::from_utf8_lossy(&out).into_owned()
}

/// The text html, js and urlquery escape. Unlike print, they name a missing value as an action does.
fn escapable(args: &[Value]) -> String {
    let named = |v: &Value| match v {
        Null => Str("<no value>".into()),
        v => v.clone(),
    };
    sprint(&args.iter().map(named).collect::<Vec<_>>())
}

/// fmt.Sprint: a space between two values when neither is a string.
fn sprint(args: &[Value]) -> String {
    let mut out = String::new();
    for (i, v) in args.iter().enumerate() {
        let string = |v: &Value| matches!(v, Str(_));
        if i > 0 && !string(v) && !string(&args[i - 1]) {
            out.push(' ');
        }
        out += &shown(v);
    }
    out
}

/// The flags, width and precision of one verb of a format, as Go's fmt keeps them.
#[derive(Clone, Default)]
struct Verb {
    width: Option<usize>,
    precision: Option<usize>,
    minus: bool,
    plus: bool,
    sharp: bool,
    space: bool,
    zero: bool,
    /// %#v: Go syntax.
    go: bool,
}

/// Digits at `at`. Like Go's parsenum, a number past a million ends the format.
fn read_size(format: &[u8], at: &mut usize) -> Option<usize> {
    let mut n = None;
    while let Some(d) = format.get(*at).filter(|b| b.is_ascii_digit()) {
        if n > Some(1_000_000) {
            *at = format.len();
            return None;
        }
        n = Some(n.unwrap_or(0) * 10 + usize::from(d - b'0'));
        *at += 1;
    }
    n
}

/// The argument of a "*". One past a million is not taken.
fn size_argument(args: &[Value], next: &mut usize) -> Option<i64> {
    let v = args.get(*next)?;
    *next += 1;
    match v {
        Int(n) if (-1_000_000..=1_000_000).contains(n) => Some(*n),
        _ => None,
    }
}

/// An explicit argument index such as [2]: whether there was one, and whether it is good.
fn argument_index(format: &[u8], at: &mut usize, next: &mut usize, count: usize) -> (bool, bool) {
    if format.get(*at) != Some(&b'[') {
        return (false, true);
    }
    let rest = &format[*at..];
    let Some(end) = rest.iter().position(|b| *b == b']') else {
        *at += 1;
        return (false, false);
    };
    let mut digits = 1;
    let n = read_size(&rest[..end], &mut digits).filter(|_| digits == end);
    *at += end + 1;
    match n {
        Some(n) if (1..=count).contains(&n) => {
            *next = n - 1;
            (true, true)
        }
        n => (n.is_some(), false),
    }
}

/// fmt.Sprintf for the values a template can have.
fn sprintf(format: &str, args: &[Value]) -> String {
    let b = format.as_bytes();
    let mut out = String::new();
    let (mut next, mut at, mut reordered) = (0, 0, false);
    while let Some(i) = format[at..].find('%') {
        out += &format[at..at + i];
        at += i + 1;
        let mut f = Verb::default();
        while let Some(c) = b.get(at) {
            match c {
                b'-' => f.minus = true,
                b'+' => f.plus = true,
                b'#' => f.sharp = true,
                b' ' => f.space = true,
                b'0' => f.zero = true,
                _ => break,
            }
            at += 1;
        }
        let mut good = true;
        let mut index = |at: &mut usize, next: &mut usize, good: &mut bool| {
            reordered |= b.get(*at) == Some(&b'[');
            let (found, fine) = argument_index(b, at, next, args.len());
            *good &= fine;
            found
        };
        let mut indexed = index(&mut at, &mut next, &mut good);
        if b.get(at) == Some(&b'*') {
            at += 1;
            let n = size_argument(args, &mut next);
            if n.is_none() {
                out += "%!(BADWIDTH)";
            }
            if n < Some(0) && n.is_some() {
                f.minus = true;
                f.zero = false;
            }
            f.width = n.map(|n| n.unsigned_abs() as usize);
            indexed = false;
        } else {
            f.width = read_size(b, &mut at);
            good &= !(indexed && f.width.is_some());
        }
        if b.get(at) == Some(&b'.') && at + 1 < b.len() {
            at += 1;
            good &= !indexed;
            indexed = index(&mut at, &mut next, &mut good);
            if b.get(at) == Some(&b'*') {
                at += 1;
                let n = size_argument(args, &mut next).filter(|n| *n >= 0);
                if n.is_none() {
                    out += "%!(BADPREC)";
                }
                f.precision = n.map(|n| n as usize);
                indexed = false;
            } else {
                f.precision = Some(read_size(b, &mut at).unwrap_or(0));
            }
        }
        if !indexed {
            index(&mut at, &mut next, &mut good);
        }
        let Some(verb) = format.get(at..).and_then(|rest| rest.chars().next()) else {
            out += "%!(NOVERB)";
            at = b.len();
            break;
        };
        at += verb.len_utf8();
        if verb == '%' {
            out.push('%');
            continue;
        }
        if !good {
            out += &format!("%!{verb}(BADINDEX)");
            continue;
        }
        let Some(v) = args.get(next) else {
            out += &format!("%!{verb}(MISSING)");
            continue;
        };
        next += 1;
        if verb == 'v' {
            f.go = std::mem::take(&mut f.sharp);
            f.plus = false;
        }
        f.value(&mut out, v, verb, true);
    }
    out += &format[at..];
    if !reordered && next < args.len() {
        let extra: Vec<String> = args[next..]
            .iter()
            .map(|v| match v {
                Null => "<nil>".into(),
                v => format!("{}={}", type_name(v), shown(v)),
            })
            .collect();
        out += &format!("%!(EXTRA {})", extra.join(", "));
    }
    out
}

impl Verb {
    /// Pads to the width; zeros only go to the left.
    fn pad(&self, out: &mut String, text: &str, zero: bool) {
        let missing = self.width.unwrap_or(0);
        let missing = missing.saturating_sub(text.chars().count());
        let fill = if zero && self.zero && !self.minus {
            '0'
        } else {
            ' '
        };
        let fill = std::iter::repeat_n(fill, missing);
        if self.minus {
            out.push_str(text);
            out.extend(fill);
        } else {
            out.extend(fill);
            out.push_str(text);
        }
    }

    /// One value. `outer` is false for the items of a list or a map.
    fn value(&self, out: &mut String, v: &Value, verb: char, outer: bool) {
        match (v, verb) {
            (Null, 'v' | 'T') if outer => return self.pad(out, "<nil>", true),
            (Null, _) if outer => return *out += &format!("%!{verb}(<nil>)"),
            (Null, _) if self.go => return *out += "interface {}(nil)",
            (Null, _) => return *out += "<nil>",
            (_, 'T') if outer => {
                let name = type_name(v);
                let end = self.precision.unwrap_or(name.len()).min(name.len());
                return self.pad(out, &name[..end], true);
            }
            (Bool(b), 't' | 'v') => return self.pad(out, &b.to_string(), true),
            (Int(n), _) if self.integer(out, *n, verb) => return,
            (Float(f), _) if self.float(out, *f, verb) => return,
            (Str(s), _) if self.string(out, s, verb) => return,
            (Arr(items), _) => {
                let (open, comma, close) = match self.go {
                    true => ("[]interface {}{", ", ", '}'),
                    false => ("[", " ", ']'),
                };
                *out += open;
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        *out += comma;
                    }
                    self.value(out, v, verb, false);
                }
                return out.push(close);
            }
            (Obj(m), _) => {
                let (open, comma, close) = match self.go {
                    true => ("map[string]interface {}{", ", ", '}'),
                    false => ("map[", " ", ']'),
                };
                *out += open;
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        *out += comma;
                    }
                    self.value(out, &Str(k.clone()), verb, false);
                    out.push(':');
                    self.value(out, v, verb, false);
                }
                return out.push(close);
            }
            _ => {}
        }
        *out += &format!("%!{verb}({}=", type_name(v));
        self.value(out, v, 'v', false);
        out.push(')');
    }

    /// Whether `verb` is one for integers.
    fn integer(&self, out: &mut String, n: i64, verb: char) -> bool {
        let size = n.unsigned_abs();
        let character = u32::try_from(n)
            .ok()
            .and_then(char::from_u32)
            .unwrap_or('\u{FFFD}');
        let mut digits = match verb {
            'v' | 'd' => size.to_string(),
            'b' => format!("{size:b}"),
            'o' | 'O' => format!("{size:o}"),
            'x' => format!("{size:x}"),
            'X' => format!("{size:X}"),
            'c' => {
                self.pad(out, &character.to_string(), true);
                return true;
            }
            'q' => {
                let text = match character {
                    '\'' => r"'\''".into(),
                    '"' => "'\"'".into(),
                    c => format!("'{}'", quoted(&c.to_string()).trim_matches('"')),
                };
                self.pad(out, &if self.plus { ascii(&text) } else { text }, true);
                return true;
            }
            'U' => {
                let places = self.precision.unwrap_or(0).max(4);
                let mut text = format!("{:X}", n as u64);
                text.insert_str(0, &"0".repeat(places.saturating_sub(text.len())));
                text.insert_str(0, "U+");
                let visible = !quoted(&character.to_string()).starts_with("\"\\");
                let known = u32::try_from(n).is_ok_and(|n| char::from_u32(n).is_some());
                if self.sharp && known && (visible || matches!(character, '"' | '\\')) {
                    text += &format!(" '{character}'");
                }
                self.pad(out, &text, false);
                return true;
            }
            _ => return false,
        };
        let signed = n < 0 || self.plus || self.space;
        let least = match (self.precision, self.width) {
            (Some(0), _) if n == 0 => {
                self.pad(out, "", false);
                return true;
            }
            (Some(p), _) => p,
            (None, Some(w)) if self.zero && !self.minus => w - usize::from(signed && w > 0),
            _ => 0,
        };
        digits.insert_str(0, &"0".repeat(least.saturating_sub(digits.len())));
        let octal = self.sharp && !digits.starts_with('0');
        let base = match verb {
            'O' if octal => "0o0",
            'O' => "0o",
            'b' if self.sharp => "0b",
            'o' if octal => "0",
            'x' if self.sharp => "0x",
            'X' if self.sharp => "0X",
            _ => "",
        };
        let sign = match n < 0 {
            true => "-",
            false if self.plus => "+",
            false if self.space => " ",
            false => "",
        };
        self.pad(out, &format!("{sign}{base}{digits}"), false);
        true
    }

    /// Whether `verb` is one for floats.
    fn float(&self, out: &mut String, f: f64, verb: char) -> bool {
        let digits = self.precision;
        let size = f.abs();
        let mut text = match verb {
            _ if !f.is_finite() && "vgGeEfFxXb".contains(verb) => {
                if f.is_nan() { "NaN" } else { "Inf" }.into()
            }
            'v' | 'g' | 'G' => match digits {
                None => go_float(size),
                Some(n) => general(size, n.max(1)),
            },
            'e' | 'E' => scientific(size, digits.unwrap_or(6)),
            'f' | 'F' => fixed(size, digits.unwrap_or(6)),
            'x' | 'X' => hexadecimal(size, digits),
            'b' => {
                let (mantissa, power) = parts(size);
                format!("{mantissa}p{:+}", power - 52)
            }
            _ => return false,
        };
        if self.sharp && f.is_finite() && verb != 'b' {
            let fill = matches!(verb, 'v' | 'g' | 'G' | 'x');
            text = with_point(&text, if fill { digits.unwrap_or(6) } else { 0 });
        }
        if matches!(verb, 'G' | 'E' | 'X') && f.is_finite() {
            text = text.to_uppercase();
        }
        let sign = match f.is_sign_negative() && !f.is_nan() {
            true => "-",
            false if self.plus || f == f64::INFINITY && !self.space => "+",
            false if self.space => " ",
            false => "",
        };
        if !f.is_finite() || sign.is_empty() || !self.zero || self.minus {
            self.pad(out, &format!("{sign}{text}"), f.is_finite());
            return true;
        }
        // Zeros go after the sign.
        *out += sign;
        let width = self.width.map(|w| w.saturating_sub(1));
        Verb {
            width,
            ..self.clone()
        }
        .pad(out, &text, true);
        true
    }

    /// Whether `verb` is one for strings.
    fn string(&self, out: &mut String, s: &str, verb: char) -> bool {
        let cut: String = match self.precision {
            Some(n) => s.chars().take(n).collect(),
            None => s.into(),
        };
        match verb {
            'v' | 'q' if self.go || verb == 'q' => {
                let plain = |c: char| (c == '\t' || !c.is_control()) && c != '`' && c != '\u{FEFF}';
                let text = if self.sharp && cut.chars().all(plain) {
                    format!("`{cut}`")
                } else if self.plus {
                    ascii(&quoted(&cut))
                } else {
                    quoted(&cut)
                };
                self.pad(out, &text, true);
            }
            'v' | 's' => self.pad(out, &cut, true),
            'x' | 'X' => {
                let bytes = to_bytes(s);
                let bytes = &bytes[..self.precision.unwrap_or(usize::MAX).min(bytes.len())];
                let before = if self.sharp { "0x" } else { "" };
                let mut text = String::from(if bytes.is_empty() { "" } else { before });
                for (i, b) in bytes.iter().enumerate() {
                    if self.space && i > 0 {
                        text.push(' ');
                        text += before;
                    }
                    text += &format!("{b:02x}");
                }
                if verb == 'X' {
                    text = text.to_uppercase();
                }
                self.pad(out, &text, true);
            }
            _ => return false,
        }
        true
    }
}

/// A quoted string with everything past ASCII escaped, as %+q.
fn ascii(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c as u32 {
            0..=0x7F => out.push(c),
            n @ ..=0xFFFF => out += &format!("\\u{n:04x}"),
            n => out += &format!("\\U{n:08x}"),
        }
    }
    out
}

/// No float has more digits than this after its point; Rust itself formats at most 65,535.
const PLACES: usize = 1100;

fn fixed(f: f64, places: usize) -> String {
    let text = format!("{f:.*}", places.min(PLACES));
    text + &"0".repeat(places.saturating_sub(PLACES))
}

fn scientific(f: f64, places: usize) -> String {
    let text = format!("{f:.*e}", places.min(PLACES));
    let (digits, n) = text.split_once('e').unwrap_or((&text, "0"));
    let n: i32 = n.parse().unwrap_or(0);
    let more = "0".repeat(places.saturating_sub(PLACES));
    let sign = if n < 0 { '-' } else { '+' };
    format!("{digits}{more}e{sign}{:02}", n.abs())
}

/// %.<n>g: `n` significant digits, without zeros at the end.
fn general(f: f64, n: usize) -> String {
    let text = scientific(f, (n - 1).min(PLACES));
    let (digits, power) = text.split_once('e').unwrap_or((&text, "0"));
    let trim = |s: &str| match s.contains('.') {
        true => s.trim_end_matches('0').trim_end_matches('.').to_string(),
        false => s.to_string(),
    };
    let digits = trim(digits);
    let power: i64 = power.parse().unwrap_or(0);
    // With digits to spare Go decides by how many the number has.
    let own = digits.len() - usize::from(digits.contains('.'));
    let limit = if n > own && own as i64 > power {
        own
    } else {
        n
    };
    if power < -4 || power >= limit as i64 {
        let sign = if power < 0 { '-' } else { '+' };
        return format!("{digits}e{sign}{:02}", power.abs());
    }
    trim(&fixed(
        f,
        usize::try_from(n as i64 - 1 - power)
            .unwrap_or(0)
            .min(PLACES),
    ))
}

/// A float as mantissa * 2^(power - 52), the mantissa with its leading bit unless it is subnormal.
fn parts(f: f64) -> (u64, i64) {
    let bits = f.to_bits();
    let (mantissa, power) = (bits & ((1 << 52) - 1), (bits >> 52 & 0x7FF) as i64);
    match power {
        0 => (mantissa, -1022),
        _ => (mantissa | 1 << 52, power - 1023),
    }
}

/// %x of a float, as strconv writes it: 0x1.4p+01.
fn hexadecimal(f: f64, places: Option<usize>) -> String {
    let (mut mantissa, mut power) = parts(f);
    if mantissa == 0 {
        power = 0;
    } else {
        // The leading bit goes to bit 60, so that each next digit is the four bits below it.
        let up = mantissa.leading_zeros() - 3;
        mantissa <<= up;
        power -= i64::from(up) - 8;
    }
    if let Some(n) = places.filter(|n| *n < 15) {
        let below = 60 - 4 * n;
        let extra = mantissa & ((1 << below) - 1);
        mantissa >>= below;
        if extra | (mantissa & 1) > 1 << (below - 1) {
            mantissa += 1;
        }
        mantissa <<= below;
        if mantissa >> 61 != 0 {
            mantissa >>= 1;
            power += 1;
        }
    }
    let digits = format!("{:015x}", mantissa & ((1 << 60) - 1));
    let digits = match places {
        None => digits.trim_end_matches('0').to_string(),
        Some(n) if n <= 15 => digits[..n].into(),
        Some(n) => digits + &"0".repeat(n - 15),
    };
    let point = if digits.is_empty() { "" } else { "." };
    let sign = if power < 0 { '-' } else { '+' };
    format!(
        "0x{}{point}{digits}p{sign}{:02}",
        mantissa >> 60,
        power.abs()
    )
}

/// What the "#" flag adds: a decimal point, and zeros up to `digits` significant digits. The "x" of
/// a hexadecimal number counts as one, as in Go.
fn with_point(text: &str, digits: usize) -> String {
    let tail = if text.starts_with("0x") { 'p' } else { 'e' };
    let (number, power) = text.split_at(text.find(tail).unwrap_or(text.len()));
    let mut out = number.to_string();
    let significant = number.trim_start_matches(['0', '.']);
    let mut used = significant.chars().filter(|c| *c != '.').count();
    if !number.contains('.') {
        used += usize::from(number == "0");
        out.push('.');
    }
    out += &"0".repeat(digits.saturating_sub(used));
    out + power
}

/// The type of a parameter.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Type {
    String,
    Int,
    List,
    Any,
    /// reflect.Value: anything, with its interface.
    Seen,
}

impl Type {
    fn name(self) -> &'static str {
        match self {
            Type::String => "string",
            Type::Int => "int",
            Type::List => "[]interface {}",
            Type::Any => "interface {}",
            Type::Seen => "reflect.Value",
        }
    }
}

/// A function's parameters, and the type of any number of further ones.
fn signature(name: &str) -> Option<(&'static [Type], Option<Type>)> {
    use Type::{Any, Int, List, Seen, String};
    Some(match name {
        "and" | "or" | "call" | "eq" | "index" | "slice" => (&[Seen], Some(Seen)),
        "len" | "not" => (&[Seen], None),
        "ge" | "gt" | "le" | "lt" | "ne" => (&[Seen, Seen], None),
        "html" | "js" | "print" | "println" | "urlquery" | "tablerow" => (&[], Some(Any)),
        "printf" => (&[String], Some(Any)),
        "autocolor" | "color" => (&[String, Any], None),
        "hyperlink" | "timefmt" | "contains" | "hasPrefix" | "hasSuffix" | "regexMatch" => {
            (&[String, String], None)
        }
        "join" | "pluck" => (&[String, List], None),
        "tablerender" => (&[], None),
        "timeago" => (&[String], None),
        "truncate" => (&[Int, Any], None),
        "replace" => (&[String, String, String], None),
        _ => return None,
    })
}

/// Why evaluation stopped.
enum Halt {
    Error(String),
    Break,
    Continue,
    Output(Fault),
}

type Eval<T> = std::result::Result<T, Halt>;

#[derive(Clone, Copy)]
enum At<'a> {
    Start,
    Node(&'a Node),
    Pipe(&'a Pipe),
}

struct Run<'a> {
    src: &'a str,
    templates: &'a BTreeMap<String, List>,
    io: &'a Io,
    now: i64,
    /// What is being evaluated, for errors.
    at: At<'a>,
    name: String,
    depth: usize,
    variables: Vec<(String, Seen)>,
    out: Vec<u8>,
    rows: Vec<Vec<String>>,
}

impl<'a> Run<'a> {
    fn fail<T>(&self, why: impl AsRef<str>) -> Eval<T> {
        let (pos, text) = match self.at {
            At::Start => (0, String::new()),
            At::Node(n) => (n.pos, n.shown()),
            At::Pipe(p) => (p.pos, p.shown()),
        };
        let before = &self.src[..pos];
        let line = 1 + before.matches('\n').count();
        let column = pos - before.rfind('\n').map_or(0, |i| i + 1);
        Err(Halt::Error(format!(
            "template: :{line}:{column}: executing {} at <{text}>: {}",
            quoted(&self.name),
            why.as_ref()
        )))
    }

    fn mark(&mut self, n: &'a Node) {
        self.at = At::Node(n);
    }

    fn walk(&mut self, dot: &Seen, list: &'a List) -> Eval<()> {
        for n in list {
            self.node(dot, n)?;
            if self.out.len() > 1 << 16 {
                print(&self.out).map_err(Halt::Output)?;
                self.out.clear();
            }
        }
        Ok(())
    }

    fn node(&mut self, dot: &Seen, n: &'a Node) -> Eval<()> {
        match &n.part {
            Part::Text(s) => self.out.extend(s.as_bytes()),
            Part::Action(p) => {
                let v = self.pipeline(dot, p)?;
                if p.variables.is_empty() {
                    match v {
                        Nothing => self.out.extend(b"<no value>"),
                        v => show(&mut self.out, &v.any()),
                    }
                }
            }
            Part::Break => return Err(Halt::Break),
            Part::Continue => return Err(Halt::Continue),
            Part::If(p, list, other) | Part::With(p, list, other) => {
                let mark = self.variables.len();
                let v = self.pipeline(dot, p)?;
                if v.truth() {
                    let with = matches!(n.part, Part::With(..));
                    self.walk(if with { &v } else { dot }, list)?;
                } else if let Some(other) = other {
                    self.walk(dot, other)?;
                }
                self.variables.truncate(mark);
            }
            Part::Range(p, list, other) => {
                let mark = self.variables.len();
                self.mark(n);
                match self.range(dot, p, list, other.as_ref()) {
                    Ok(()) | Err(Halt::Break) => {}
                    e => return e,
                }
                self.variables.truncate(mark);
            }
            Part::Template(name, p) => {
                self.mark(n);
                let templates = self.templates;
                let Some(list) = templates.get(name) else {
                    return self.fail(format!("template {} not defined", quoted(name)));
                };
                if self.depth == 100_000 {
                    return self.fail("exceeded maximum template depth (100000)");
                }
                let dot = match p {
                    Some(p) => self.pipeline(dot, p)?,
                    None => Nothing,
                };
                let outer = std::mem::replace(&mut self.variables, vec![("$".into(), dot.clone())]);
                let from = std::mem::replace(&mut self.name, name.clone());
                self.depth += 1;
                self.walk(&dot, list)?;
                self.depth -= 1;
                (self.variables, self.name) = (outer, from);
            }
            _ => {}
        }
        Ok(())
    }

    fn range(
        &mut self,
        dot: &Seen,
        p: &'a Pipe,
        list: &'a List,
        other: Option<&'a List>,
    ) -> Eval<()> {
        let v = self.pipeline(dot, p)?;
        // One by one, because a number can be a huge count.
        let items: Box<dyn Iterator<Item = (Seen, Seen)>> = match &v {
            Plain(Arr(items)) => Box::new(
                items
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (Plain(Int(i as i64)), Boxed(v.clone()))),
            ),
            Plain(Obj(m)) => Box::new(
                m.iter()
                    .map(|(k, v)| (Plain(Str(k.clone())), Boxed(v.clone()))),
            ),
            Plain(Int(n)) => {
                if p.variables.len() > 1 {
                    return self.fail(format!(
                        "can't use {n} to iterate over more than one variable"
                    ));
                }
                Box::new((0..*n).map(|i| (Nothing, Plain(Int(i)))))
            }
            Byte(n) if p.variables.len() < 2 => Box::new((0..*n).map(|i| (Nothing, Byte(i)))),
            Nothing => Box::new(std::iter::empty()),
            v => return self.fail(format!("range can't iterate over {}", shown(&v.any()))),
        };
        let mark = self.variables.len();
        let mut none = true;
        for (key, item) in items {
            none = false;
            let values = match p.variables.len() {
                0 => vec![],
                1 => vec![item.clone()],
                _ => vec![key, item.clone()],
            };
            let first = mark - values.len().min(mark);
            for (i, v) in values.into_iter().enumerate() {
                if p.assigns {
                    self.assign(&p.variables[i], v)?;
                } else {
                    self.variables[first + i].1 = v;
                }
            }
            match self.walk(&item, list) {
                Ok(()) | Err(Halt::Continue) => {}
                e => return e,
            }
            self.variables.truncate(mark);
        }
        match other {
            Some(other) if none => self.walk(dot, other),
            _ => Ok(()),
        }
    }

    fn assign(&mut self, name: &str, v: Seen) -> Eval<()> {
        match self.variables.iter_mut().rev().find(|(n, _)| n == name) {
            Some(own) => {
                own.1 = v;
                Ok(())
            }
            None => self.fail(format!("undefined variable: {name}")),
        }
    }

    fn pipeline(&mut self, dot: &Seen, p: &'a Pipe) -> Eval<Seen> {
        self.at = At::Pipe(p);
        let mut value = None;
        for c in &p.commands {
            value = Some(self.command(dot, c, value.take())?.open());
        }
        let value = value.unwrap_or(Nothing);
        for name in &p.variables {
            if p.assigns {
                self.assign(name, value.clone())?;
            } else {
                self.variables.push((name.clone(), value.clone()));
            }
        }
        Ok(value)
    }

    /// `last` is the value of the command before, which becomes the last argument.
    fn command(&mut self, dot: &Seen, c: &'a Node, last: Option<Seen>) -> Eval<Seen> {
        let Part::Command(args) = &c.part else {
            return self.fail("not a command");
        };
        let first = &args[0];
        if let Part::Function(name) = &first.part {
            self.mark(first);
            return self.call(dot, name, c, &args[1..], last);
        }
        let given = args.len() > 1 || last.is_some();
        if let Part::Field(names) | Part::Chain(_, names) = &first.part {
            return self.fields(dot, first, names, given);
        }
        if let Part::Variable(names) = &first.part
            && names.len() > 1
        {
            return self.fields(dot, first, &names[1..], given);
        }
        if !matches!(first.part, Part::Group(_)) {
            self.mark(first);
        }
        if given {
            let shown = first.shown();
            return self.fail(format!("can't give argument to non-function {shown}"));
        }
        if let Part::Nil = first.part {
            return self.fail("nil is not a command");
        }
        self.operand(dot, first)
    }

    /// The value of an operand that is not a function with arguments.
    fn operand(&mut self, dot: &Seen, n: &'a Node) -> Eval<Seen> {
        if !matches!(n.part, Part::Group(_)) {
            self.mark(n);
        }
        Ok(match &n.part {
            Part::Dot => dot.clone(),
            Part::Bool(b) => Plain(Bool(*b)),
            Part::String(_, s) => Plain(s.as_str().into()),
            Part::Number(text, number) => {
                let float = text.contains(['.', 'e', 'E', 'p', 'P'])
                    && !text.starts_with('\'')
                    && !text.to_ascii_lowercase().contains("0x");
                match (number.float, number.int) {
                    (Some(f), _) if float => Plain(Float(f)),
                    (_, Some(n)) => Plain(Int(n)),
                    _ => return self.fail(format!("{text} overflows int")),
                }
            }
            Part::Group(p) => self.pipeline(dot, p)?,
            Part::Function(name) => self.call(dot, name, n, &[], None)?,
            Part::Field(names) | Part::Chain(_, names) => self.fields(dot, n, names, false)?,
            Part::Variable(names) if names.len() > 1 => self.fields(dot, n, &names[1..], false)?,
            Part::Variable(names) => self.variable(&names[0])?,
            _ => Nothing,
        })
    }

    fn variable(&self, name: &str) -> Eval<Seen> {
        match self.variables.iter().rev().find(|(n, _)| n == name) {
            Some((_, v)) => Ok(v.clone()),
            None => self.fail(format!("undefined variable: {name}")),
        }
    }

    /// Follows .a.b.c from what `n` starts with. Data has no methods, so the last field takes no
    /// arguments.
    fn fields(&mut self, dot: &Seen, n: &'a Node, names: &[String], given: bool) -> Eval<Seen> {
        self.mark(n);
        let mut v = match &n.part {
            Part::Chain(own, _) => {
                if let Part::Nil = own.part {
                    let shown = n.shown();
                    return self.fail(format!("indirection through explicit nil in {shown}"));
                }
                self.operand(dot, own)?
            }
            Part::Variable(all) => self.variable(&all[0])?,
            _ => dot.clone(),
        };
        for (i, name) in names.iter().enumerate() {
            let own = match &v {
                Nothing => return Ok(Nothing),
                Boxed(Null) => {
                    return self.fail(format!("nil pointer evaluating interface {{}}.{name}"));
                }
                Plain(Obj(m)) | Boxed(Obj(m)) => {
                    if given && i + 1 == names.len() {
                        return self.fail(format!("{name} is not a method but has arguments"));
                    }
                    m.get(name.as_str()).cloned()
                }
                v => {
                    return self.fail(format!(
                        "can't evaluate field {name} in type {}",
                        v.type_name()
                    ));
                }
            };
            v = own.map_or(Nothing, Boxed);
        }
        Ok(v)
    }

    /// Checks a value against a parameter's type, as Go's reflection would convert it.
    fn fit(&self, v: Seen, t: Type) -> Eval<Seen> {
        if let Nothing = v {
            return match t {
                Type::Any => Ok(Boxed(Null)),
                Type::List => Ok(Plain(Arr(Rc::default()))),
                Type::Seen => Ok(Nothing),
                t => self.fail(format!("invalid value; expected {}", t.name())),
            };
        }
        let good = match (t, &v) {
            (Type::Any | Type::Seen, _) => return Ok(v),
            (Type::String, Plain(Str(_)) | Boxed(Str(_)))
            | (Type::Int, Plain(Int(_)))
            | (Type::List, Plain(Arr(_)) | Boxed(Arr(_))) => true,
            _ => false,
        };
        if good {
            return Ok(v);
        }
        let got = match &v {
            Boxed(own) => type_name(own),
            v => v.type_name(),
        };
        self.fail(format!(
            "wrong type for value; expected {}; got {got}",
            t.name()
        ))
    }

    fn argument(&mut self, dot: &Seen, n: &'a Node, t: Type) -> Eval<Seen> {
        self.mark(n);
        match &n.part {
            Part::Nil => match t {
                Type::Any => Ok(Boxed(Null)),
                Type::List => Ok(Plain(Arr(Rc::default()))),
                Type::Seen => Ok(Nothing),
                t => self.fail(format!("cannot assign nil to {}", t.name())),
            },
            Part::Bool(_) | Part::String(..) | Part::Number(..) => {
                let good = match (&n.part, t) {
                    (_, Type::Any | Type::Seen) => true,
                    (Part::String(..), Type::String) => true,
                    (Part::Number(_, number), Type::Int) => {
                        if let Some(n) = number.int {
                            return Ok(Plain(Int(n)));
                        }
                        false
                    }
                    _ => false,
                };
                if good {
                    return self.operand(dot, n);
                }
                let shown = n.shown();
                match t {
                    Type::String => self.fail(format!("expected string; found {shown}")),
                    Type::Int => self.fail(format!("expected integer; found {shown}")),
                    t => self.fail(format!("can't handle {shown} for arg of type {}", t.name())),
                }
            }
            _ => {
                let v = self.operand(dot, n)?;
                self.fit(v, t)
            }
        }
    }

    fn call(
        &mut self,
        dot: &Seen,
        name: &str,
        whole: &'a Node,
        args: &'a [Node],
        last: Option<Seen>,
    ) -> Eval<Seen> {
        let Some((fixed, more)) = signature(name) else {
            return self.fail(format!("{} is not a defined function", quoted(name)));
        };
        let given = args.len() + usize::from(last.is_some());
        if more.is_some() && given < fixed.len() {
            return self.fail(format!(
                "wrong number of args for {name}: want at least {} got {}",
                fixed.len(),
                args.len()
            ));
        }
        if more.is_none() && given != fixed.len() {
            return self.fail(format!(
                "wrong number of args for {name}: want {} got {given}",
                fixed.len()
            ));
        }
        let kind = |i: usize| fixed.get(i).copied().or(more).unwrap_or(Type::Any);
        let mut values = vec![];
        for (i, a) in args.iter().enumerate() {
            let v = self.argument(dot, a, kind(i))?;
            // and, or: the rest is not evaluated.
            if matches!(name, "and" | "or") && v.truth() == (name == "or") {
                return Ok(v);
            }
            values.push(v);
        }
        if let Some(v) = last {
            values.push(self.fit(v, kind(args.len()))?);
        }
        if matches!(name, "and" | "or") {
            return Ok(values.pop().unwrap_or(Nothing));
        }
        if name == "call" {
            let own = args.first().map_or("<nil>".into(), Node::shown);
            self.mark(whole);
            return self.fail(match values.swap_remove(0).open() {
                Nothing => "error calling call: call of nil".into(),
                v => format!(
                    "error calling call: non-function {own} of type {}",
                    v.type_name()
                ),
            });
        }
        match self.apply(name, &values) {
            Ok(v) => Ok(v),
            Err(why) => {
                self.mark(whole);
                self.fail(format!("error calling {name}: {why}"))
            }
        }
    }

    fn apply(&mut self, name: &str, a: &[Seen]) -> Outcome<Seen> {
        // The arguments as strings, where the signature says they are.
        let s = |i: usize| match a.get(i) {
            Some(Plain(Str(s)) | Boxed(Str(s))) => s.to_string(),
            _ => String::new(),
        };
        let list = |i: usize| match a.get(i) {
            Some(Plain(Arr(l)) | Boxed(Arr(l))) => l.clone(),
            _ => Rc::default(),
        };
        let all = || a.iter().map(Seen::any).collect::<Vec<_>>();
        let text = |s: String| Ok(Plain(s.into()));
        match name {
            "not" => Ok(Plain(Bool(!a[0].truth()))),
            "len" => match &a[0] {
                Nothing => Err("reflect: call of reflect.Value.Type on zero Value".into()),
                Boxed(Null) => Err("len of nil pointer".into()),
                Plain(v) | Boxed(v) => match v {
                    Str(s) => Ok(Plain(Int(to_bytes(s).len() as i64))),
                    Arr(l) => Ok(Plain(Int(l.len() as i64))),
                    Obj(m) => Ok(Plain(Int(m.len() as i64))),
                    v => Err(format!("len of type {}", type_name(v))),
                },
                v => Err(format!("len of type {}", v.type_name())),
            },
            "index" => index(a),
            "slice" => slice(a),
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" => Ok(Plain(Bool(relation(name, a)?))),
            "print" => text(sprint(&all())),
            "println" => {
                let parts: Vec<String> = all().iter().map(shown).collect();
                text(parts.join(" ") + "\n")
            }
            "printf" => text(sprintf(&s(0), &all()[1..])),
            "html" => {
                let mut out = String::new();
                for c in escapable(&all()).chars() {
                    match c {
                        '\0' => out.push('\u{FFFD}'),
                        '"' => out += "&#34;",
                        '\'' => out += "&#39;",
                        '&' => out += "&amp;",
                        '<' => out += "&lt;",
                        '>' => out += "&gt;",
                        c => out.push(c),
                    }
                }
                text(out)
            }
            "js" => {
                let mut out = String::new();
                for c in escapable(&all()).chars() {
                    match c {
                        '\\' => out += r"\\",
                        '\'' => out += r"\'",
                        '"' => out += "\\\"",
                        '<' | '>' | '&' | '=' => out += &format!("\\u{:04X}", c as u32),
                        c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => {
                            out += &format!("\\u{:04X}", c as u32);
                        }
                        c => out.push(c),
                    }
                }
                text(out)
            }
            "urlquery" => text(crate::http::escape(&escapable(&all())).replace("%20", "+")),
            "color" | "autocolor" => {
                let s1 = scalar(&a[1].any())?;
                if name == "autocolor" && !self.io.color || s(0).is_empty() {
                    return text(s1);
                }
                text(format!("{}{s1}\x1b[0m", color_code(&s(0))))
            }
            "hyperlink" => {
                let (link, label) = (s(0), s(1));
                let label = if label.is_empty() { &link } else { &label };
                text(format!("\x1b]8;;{link}\x1b\\{label}\x1b]8;;\x1b\\"))
            }
            "join" => {
                let parts: Outcome<Vec<String>> = list(1).iter().map(scalar).collect();
                text(parts?.join(&s(0)))
            }
            "pluck" => {
                let mut out = vec![];
                for v in list(1).iter() {
                    let Obj(m) = v else {
                        let got = match v {
                            Null => "nil",
                            v => type_name(v),
                        };
                        return Err(format!(
                            "interface conversion: interface {{}} is {got}, not map[string]interface {{}}"
                        ));
                    };
                    out.push(m.get(s(0).as_str()).cloned().unwrap_or_default());
                }
                Ok(Plain(Arr(Rc::new(out))))
            }
            "tablerow" => {
                let mut row = vec![];
                for v in all() {
                    let cell = scalar(&v).map_err(|e| format!("failed to write table row: {e}"))?;
                    row.push(cell);
                }
                if !row.is_empty() {
                    self.rows.push(row);
                }
                text(String::new())
            }
            "tablerender" => {
                self.table()?;
                text(String::new())
            }
            "timeago" => {
                let t = parse_time(&s(0))?;
                let ago = self.now - (t.unix * 1000 + t.nanos / 1_000_000);
                text(time_ago(ago))
            }
            "timefmt" => {
                let t = parse_time(&s(1))?;
                text(format_time(&t, &s(0)))
            }
            "truncate" => {
                let width = match a[0] {
                    // As in Go, a width below zero is no limit.
                    Plain(Int(n)) => usize::try_from(n).unwrap_or(usize::MAX),
                    _ => 0,
                };
                match a[1].any() {
                    Null => text(String::new()),
                    Str(s) => text(truncate(width, &s)),
                    v => Err(format!(
                        "invalid value; expected string, got {}",
                        type_name(&v)
                    )),
                }
            }
            "contains" => Ok(Plain(Bool(s(1).contains(&s(0))))),
            "hasPrefix" => Ok(Plain(Bool(s(1).starts_with(&s(0))))),
            "hasSuffix" => Ok(Plain(Bool(s(1).ends_with(&s(0))))),
            "regexMatch" => {
                let text: Vec<char> = s(1).chars().collect();
                let found = Regex::new(&s(0)).is_ok_and(|re| re.find(&text, 0).is_some());
                Ok(Plain(Bool(found)))
            }
            "replace" => text(s(2).replace(&s(0), &s(1))),
            _ => Ok(Nothing),
        }
    }

    /// Prints the rows so far, their columns aligned to the terminal's width.
    fn table(&mut self) -> Outcome<()> {
        let rows = std::mem::take(&mut self.rows);
        let Some(first) = rows.first() else {
            return Ok(());
        };
        let columns = first.len();
        let mut longest = vec![0; columns];
        for row in &rows {
            if row.len() > columns {
                return Err("a table row has more columns than the first one".into());
            }
            for (most, cell) in longest.iter_mut().zip(row) {
                *most = display_width(cell).max(*most);
            }
        }
        let widths = column_widths(&longest, self.io.width());
        for row in &rows {
            let mut line = String::new();
            for (i, cell) in row.iter().enumerate() {
                if i > 0 {
                    line += "  ";
                }
                // Only the first line of a cell is shown.
                let cell = match cell.find(['\r', '\n']) {
                    Some(end) => format!("{}...", &cell[..end]),
                    None => cell.clone(),
                };
                let cell = truncate(widths[i], &cell);
                line += &cell;
                if i + 1 < columns {
                    let fill = widths[i].saturating_sub(display_width(&cell));
                    line += &" ".repeat(fill);
                }
            }
            self.out.extend(to_bytes(&line));
            self.out.push(b'\n');
        }
        Ok(())
    }
}

/// A scalar as text; a list, a map or a constant integer is an error, as in gh.
fn scalar(v: &Value) -> Outcome<String> {
    match (plain(v), v) {
        (Some(_), Str(s)) => Ok(s.to_string()),
        (Some(b), _) => Ok(String::from_utf8_lossy(&b).into_owned()),
        (None, v) => Err(format!("cannot convert type to string: {}", shown(v))),
    }
}

/// A position given to index or slice.
fn position(v: &Seen, len: usize) -> Outcome<usize> {
    let n = match v.clone().open() {
        Nothing => return Err("cannot index slice/array with nil".into()),
        Plain(Int(n)) => n,
        Byte(b) => b.into(),
        v => {
            return Err(format!(
                "cannot index slice/array with type {}",
                v.type_name()
            ));
        }
    };
    match usize::try_from(n) {
        Ok(at) if at <= len => Ok(at),
        _ => Err(format!("index out of range: {n}")),
    }
}

fn index(a: &[Seen]) -> Outcome<Seen> {
    let mut v = a[0].clone().open();
    if let Nothing = v {
        return Err("index of untyped nil".into());
    }
    for key in &a[1..] {
        v = match v {
            Boxed(Null) => return Err("index of nil pointer".into()),
            Plain(Arr(items)) | Boxed(Arr(items)) => {
                let at = position(key, items.len())?;
                match items.get(at) {
                    Some(v) => Boxed(v.clone()),
                    None => return Err("reflect: slice index out of range".into()),
                }
            }
            Plain(Str(s)) | Boxed(Str(s)) => {
                let bytes = to_bytes(&s);
                match bytes.get(position(key, bytes.len())?) {
                    Some(b) => Byte(*b),
                    None => return Err("reflect: string index out of range".into()),
                }
            }
            Plain(Obj(m)) | Boxed(Obj(m)) => match key.clone().open() {
                Plain(Str(k)) => Boxed(m.get(&k).cloned().unwrap_or_default()),
                Nothing => return Err("value is nil; should be of type string".into()),
                k => {
                    return Err(format!(
                        "value has type {}; should be string",
                        k.type_name()
                    ));
                }
            },
            v => {
                return Err(format!("can't index item of type {}", v.open().type_name()));
            }
        };
    }
    Ok(v)
}

fn slice(a: &[Seen]) -> Outcome<Seen> {
    let v = match a[0].clone().open() {
        Nothing => return Err("slice of untyped nil".into()),
        v => v,
    };
    if a.len() > 4 {
        return Err(format!("too many slice indexes: {}", a.len() - 1));
    }
    let len = match &v {
        Plain(Str(_)) if a.len() == 4 => return Err("cannot 3-index slice a string".into()),
        Plain(Str(s)) => to_bytes(s).len(),
        Plain(Arr(items)) => items.len(),
        v => return Err(format!("can't slice item of type {}", v.type_name())),
    };
    let mut at = [0, len, len];
    for (at, key) in at.iter_mut().zip(&a[1..]) {
        *at = position(key, len)?;
    }
    for (low, high) in [(at[0], at[1]), (at[1], at[2])] {
        if low > high {
            return Err(format!("invalid slice index: {low} > {high}"));
        }
    }
    Ok(match v {
        Plain(Str(s)) => {
            let part = &to_bytes(&s)[at[0]..at[1]];
            Plain(String::from_utf8_lossy(part).into_owned().into())
        }
        Plain(Arr(items)) => Plain(Arr(Rc::new(items[at[0]..at[1]].to_vec()))),
        v => v,
    })
}

/// Which values can be compared with which.
fn basic(v: &Seen) -> u8 {
    match v {
        Plain(Bool(_)) => 1,
        Plain(Int(_)) => 2,
        Plain(Float(_)) => 3,
        Plain(Str(_)) => 4,
        Byte(_) => 5,
        _ => 0,
    }
}

fn number_of(v: &Seen) -> f64 {
    match v {
        Plain(Int(n)) => *n as f64,
        Plain(Float(f)) => *f,
        Byte(b) => (*b).into(),
        _ => 0.0,
    }
}

fn relation(name: &str, a: &[Seen]) -> Outcome<bool> {
    let mixed = |a: &Seen, b: &Seen| {
        Err(format!(
            "incompatible types for comparison: {} and {}",
            a.type_name(),
            b.type_name()
        ))
    };
    // An integer and a byte compare by value.
    let together = |a: &Seen, b: &Seen| {
        basic(a) == basic(b) || basic(a).min(basic(b)) == 2 && basic(a).max(basic(b)) == 5
    };
    let equal = |a: &Seen, b: &Seen| -> Outcome<bool> {
        if !together(a, b) {
            return match (a, b) {
                (Nothing, _) | (_, Nothing) => Ok(false),
                (a, b) => mixed(a, b),
            };
        }
        match (a, b) {
            (Plain(Bool(a)), Plain(Bool(b))) => Ok(a == b),
            (Plain(Str(a)), Plain(Str(b))) => Ok(a == b),
            (Plain(Int(a)), Plain(Int(b))) => Ok(a == b),
            (a, b) if basic(a) > 0 => Ok(number_of(a) == number_of(b)),
            (Nothing, Nothing) => Ok(true),
            (Nothing, _) | (_, Nothing) => Ok(false),
            (a, b) if a.type_name() != b.type_name() => Err(format!(
                "non-comparable types {}: {}, {}: {}",
                sprintf("%s", &[a.any()]),
                a.type_name(),
                b.type_name(),
                shown(&b.any())
            )),
            (_, b) => Err(format!(
                "non-comparable type {}: {}",
                sprintf("%s", &[b.any()]),
                b.type_name()
            )),
        }
    };
    let first = a[0].clone().open();
    if name == "eq" || name == "ne" {
        if a.len() < 2 {
            return Err("missing argument for comparison".into());
        }
        for b in &a[1..] {
            if equal(&first, &b.clone().open())? {
                return Ok(name == "eq");
            }
        }
        return Ok(name == "ne");
    }
    let second = a[1].clone().open();
    if basic(&first) == 0 || basic(&second) == 0 {
        return Err("invalid type for comparison".into());
    }
    if !together(&first, &second) {
        return mixed(&first, &second);
    }
    let less = match (&first, &second) {
        (Plain(Bool(_)), _) => return Err("invalid type for comparison".into()),
        (Plain(Str(a)), Plain(Str(b))) => a < b,
        (Plain(Int(a)), Plain(Int(b))) => a < b,
        (a, b) => number_of(a) < number_of(b),
    };
    Ok(match name {
        "lt" => less,
        "ge" => !less,
        "le" => less || equal(&first, &second)?,
        _ => !(less || equal(&first, &second)?),
    })
}

/// The escape sequence for a style of mgutz/ansi, such as red+b or 208+u:blue+h.
fn color_code(style: &str) -> String {
    if style == "reset" {
        return "\x1b[0m".into();
    }
    if style == "off" {
        return String::new();
    }
    let (front, back) = match style.split_once(':') {
        Some((f, b)) => (f, b.split(':').next().unwrap_or_default()),
        None => (style, ""),
    };
    let parts = |s: &str| {
        let mut parts = s.split('+');
        let mut next = || parts.next().unwrap_or_default().to_string();
        (next(), next())
    };
    let named = |name: &str| {
        let names = [
            "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
        ];
        match name {
            "default" => 9,
            name => names.iter().position(|n| *n == name).unwrap_or(0),
        }
    };
    let ((name, look), (back, back_look)) = (parts(front), parts(back));
    let mut codes = vec!["0".to_string()];
    for (letter, code) in [("b", 1), ("d", 2), ("B", 5), ("u", 4), ("i", 7), ("s", 9)] {
        if look.contains(letter) {
            codes.push(code.to_string());
        }
    }
    for (name, look, wide, usual, bright) in
        [(&name, &look, 38, 30, 90), (&back, &back_look, 48, 40, 100)]
    {
        if name.is_empty() && wide == 48 {
            continue;
        }
        codes.push(match name.parse::<i64>() {
            Ok(n) => format!("{wide};5;{n}"),
            Err(_) => {
                let base = if look.contains('h') { bright } else { usual };
                (base + named(name)).to_string()
            }
        });
    }
    format!("\x1b[{}m", codes.join(";"))
}

/// "2 days ago"; `ago` is in milliseconds.
fn time_ago(ago: i64) -> String {
    let minutes = ago / 60_000;
    let hours = minutes / 60;
    let (n, unit) = match () {
        () if ago < 60_000 => return "just now".into(),
        () if minutes < 60 => (minutes, "minute"),
        () if hours < 24 => (hours, "hour"),
        () if hours < 720 => (hours / 24, "day"),
        () if hours < 8760 => (hours / 24 / 30, "month"),
        () => (hours / 8760, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// Go's time package quotes text its own way: only ASCII stays as it is.
fn time_quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for b in s.bytes() {
        match b {
            b'"' | b'\\' => out.extend(['\\', b as char]),
            b' '..=b'\x7f' => out.push(b as char),
            b => out += &format!("\\x{b:02x}"),
        }
    }
    out + "\""
}

/// Go's time.Parse with RFC 3339.
fn parse_time(text: &str) -> Outcome<Time> {
    let layout = "2006-01-02T15:04:05Z07:00";
    let head = format!("parsing time {}", time_quoted(text));
    let mut rest = text;
    let mut fields = [0i64; 6];
    let steps = [
        ("2006", 4, "-"),
        ("01", 2, "-"),
        ("02", 2, "T"),
        ("15", 2, ":"),
        ("04", 2, ":"),
        ("05", 2, ""),
    ];
    let unlike = |rest: &str, part: &str| {
        Err(format!(
            "{head} as {}: cannot parse {} as {}",
            time_quoted(layout),
            time_quoted(rest),
            time_quoted(part)
        ))
    };
    let mut nanos = 0;
    for (i, (part, len, after)) in steps.into_iter().enumerate() {
        let digits = rest
            .get(..len)
            .filter(|d| d.bytes().all(|b| b.is_ascii_digit()));
        let Some(n) = digits.and_then(|d| d.parse().ok()) else {
            return unlike(rest, part);
        };
        let range = [0..=9999, 1..=12, 1..=31, 0..=23, 0..=59, 0..=59][i].clone();
        if !range.contains(&n) {
            let what = ["year", "month", "day", "hour", "minute", "second"][i];
            return Err(format!("{head}: {what} out of range"));
        }
        fields[i] = n;
        rest = &rest[len..];
        let Some(next) = rest.strip_prefix(after) else {
            return unlike(rest, after);
        };
        rest = next;
    }
    if rest.starts_with(['.', ',']) && rest[1..].starts_with(|c: char| c.is_ascii_digit()) {
        let digits = rest[1..].bytes().take_while(u8::is_ascii_digit).count();
        let part = &rest[1..=digits.min(9)];
        nanos = format!("{part:0<9}").parse().unwrap_or(0);
        rest = &rest[1 + digits..];
    }
    let [year, month, day, hour, minute, second] = fields;
    let mut offset = None;
    if let Some(next) = rest.strip_prefix('Z') {
        rest = next;
    } else {
        let shape = rest.get(..6).is_some_and(|z| {
            let b = z.as_bytes();
            matches!(b[0], b'+' | b'-')
                && b[3] == b':'
                && [1, 2, 4, 5].iter().all(|i| b[*i].is_ascii_digit())
        });
        if !shape {
            return unlike(rest, "Z07:00");
        }
        let n = |at: usize| rest[at..at + 2].parse::<i64>().unwrap_or(0);
        if n(1) > 24 || n(4) > 60 {
            return Err(format!("{head}: time zone offset hour out of range"));
        }
        let secs = n(1) * 3600 + n(4) * 60;
        offset = Some(if rest.starts_with('-') { -secs } else { secs });
        rest = &rest[6..];
    }
    if !rest.is_empty() {
        return Err(format!("{head}: extra text: {}", time_quoted(rest)));
    }
    if days(year, month + 1, 1) - days(year, month, 1) < day {
        return Err(format!("{head}: day out of range"));
    }
    let clock = hour * 3600 + minute * 60 + second;
    let unix = days(year, month, day) * 86_400 + clock - offset.unwrap_or(0);
    let mut t = Time::utc(unix, nanos);
    if let Some(offset) = offset {
        let (own, zone) = local_zone(unix);
        t.offset = offset;
        t.zone = if own == offset { zone } else { String::new() };
    }
    Ok(t)
}

/// Go's Time.Format: the layout shows how Mon Jan 2 15:04:05 MST 2006 would be written.
fn format_time(t: &Time, layout: &str) -> String {
    // The longer of two that start alike comes first.
    const PARTS: [&str; 33] = [
        "January",
        "Jan",
        "Monday",
        "Mon",
        "MST",
        "2006",
        "-07:00:00",
        "-07:00",
        "-070000",
        "-0700",
        "-07",
        "Z07:00:00",
        "Z07:00",
        "Z070000",
        "Z0700",
        "Z07",
        "__2",
        "_2",
        "002",
        "01",
        "02",
        "03",
        "04",
        "05",
        "06",
        "15",
        "PM",
        "pm",
        "1",
        "2",
        "3",
        "4",
        "5",
    ];
    let c = t.civil();
    let hour = if c.hour % 12 == 0 { 12 } else { c.hour % 12 };
    let mut out = String::new();
    let mut rest = layout;
    while let Some(first) = rest.chars().next() {
        // A fraction of a second: a point and 0s or 9s, not followed by a digit.
        if matches!(first, '.' | ',') {
            let digit = rest[1..].chars().next().filter(|c| matches!(c, '0' | '9'));
            if let Some(digit) = digit {
                let len = rest[1..].chars().take_while(|c| *c == digit).count();
                if !rest[1 + len..].starts_with(|c: char| c.is_ascii_digit()) {
                    let all = format!("{:09}", t.nanos);
                    let mut part = all[..len.min(9)].to_string();
                    if digit == '9' {
                        part = part.trim_end_matches('0').into();
                    }
                    if !part.is_empty() {
                        out.push(first);
                        out += &part;
                    }
                    rest = &rest[1 + len..];
                    continue;
                }
            }
        }
        // "Jan" starts a word such as "January", but not "Janet".
        let found = PARTS.iter().find(|p| {
            rest.starts_with(**p)
                && !(matches!(**p, "Jan" | "Mon")
                    && rest[3..].starts_with(|c: char| c.is_ascii_lowercase()))
                && !(**p == "_2" && rest.starts_with("_2006"))
        });
        let Some(part) = found else {
            out.push(first);
            rest = &rest[first.len_utf8()..];
            continue;
        };
        rest = &rest[part.len()..];
        out += &match *part {
            "January" => MONTHS[(c.month - 1) as usize].to_string(),
            "Jan" => MONTHS[(c.month - 1) as usize][..3].to_string(),
            "Monday" => DAYS[c.weekday as usize].to_string(),
            "Mon" => DAYS[c.weekday as usize][..3].to_string(),
            "2006" => format!("{:04}", c.year),
            "06" => format!("{:02}", c.year.rem_euclid(100)),
            "01" => format!("{:02}", c.month),
            "1" => c.month.to_string(),
            "02" => format!("{:02}", c.day),
            "_2" => format!("{:2}", c.day),
            "2" => c.day.to_string(),
            "002" => format!("{:03}", c.yearday),
            "__2" => format!("{:3}", c.yearday),
            "15" => format!("{:02}", c.hour),
            "03" => format!("{hour:02}"),
            "3" => hour.to_string(),
            "04" => format!("{:02}", c.minute),
            "4" => c.minute.to_string(),
            "05" => format!("{:02}", c.second),
            "5" => c.second.to_string(),
            "PM" => if c.hour < 12 { "AM" } else { "PM" }.to_string(),
            "pm" => if c.hour < 12 { "am" } else { "pm" }.to_string(),
            "MST" if !t.zone.is_empty() => t.zone.clone(),
            zone => {
                let n = t.offset.abs();
                let sign = if t.offset < 0 { '-' } else { '+' };
                let (h, m, s) = (n / 3600, n / 60 % 60, n % 60);
                match zone {
                    z if z.starts_with('Z') && t.offset == 0 => "Z".into(),
                    "-07" | "Z07" => format!("{sign}{h:02}"),
                    "-07:00" | "Z07:00" => format!("{sign}{h:02}:{m:02}"),
                    "-07:00:00" | "Z07:00:00" => format!("{sign}{h:02}:{m:02}:{s:02}"),
                    "-070000" | "Z070000" => format!("{sign}{h:02}{m:02}{s:02}"),
                    _ => format!("{sign}{h:02}{m:02}"),
                }
            }
        };
    }
    out
}

pub fn render(doc: &[u8], template: &str, io: &Io) -> Result<()> {
    // Templates may call themselves up to 100,000 deep.
    deep(|_| run(doc, template, io))
}

fn run(doc: &[u8], template: &str, io: &Io) -> Result<()> {
    let parser = Parser {
        lexer: Lexer {
            src: template,
            pos: 0,
            start: 0,
            inside: false,
            parens: 0,
            failed: false,
        },
        ahead: vec![],
        line: 1,
        action_line: 0,
        ranges: 0,
        depth: 0,
        variables: vec!["$".into()],
        templates: BTreeMap::new(),
    };
    let templates = parser.template().map_err(Fault::Other)?;
    let data = Reader::document(doc)
        .and_then(|j| j.decode())
        .map_err(Fault::Other)?;
    let data = match data {
        Null => Nothing,
        v => Plain(v),
    };
    // Not freed value by value at the end: the process is about to exit.
    let _kept = std::mem::ManuallyDrop::new(data.clone());
    let mut run = Run {
        src: template,
        templates: &templates,
        io,
        now: now_ms(),
        at: At::Start,
        name: String::new(),
        depth: 0,
        variables: vec![("$".into(), data.clone())],
        out: vec![],
        rows: vec![],
    };
    let root = templates.get("");
    let done = root.map_or(Ok(()), |list| run.walk(&data, list));
    let done = match done {
        // What a tablerow added without a tablerender.
        Ok(()) => run
            .table()
            .map_err(|e| Fault::Other(format!("failed to render table: {e}"))),
        Err(Halt::Error(e)) => Err(Fault::Other(e)),
        Err(Halt::Output(f)) => Err(f),
        Err(Halt::Break | Halt::Continue) => Ok(()),
    };
    print(&run.out)?;
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_printf_verbs_it_formats_as_go() {
        let (f, n) = (Float(2.5), Int(-255));
        let text = |format: &str, args: &[Value]| sprintf(format, args);
        assert_eq!(
            text("%6.2f|%-6v|%06d|%x", &[f, "a".into(), n.clone(), n]),
            "  2.50|a     |-00255|-ff"
        );
        assert_eq!(text("%d %s", &["a".into()]), "%!d(string=a) %!s(MISSING)");
        assert_eq!(
            text("%v%%", &[Null, Bool(true)]),
            "<nil>%%!(EXTRA bool=true)"
        );
        assert_eq!(go_float(1_791_270_000_000.0), "1.79127e+12");
        assert_eq!(
            [go_float(0.00001), go_float(123_456.5)],
            ["1e-05", "123456.5"]
        );
    }

    #[test]
    fn given_a_time_it_reads_and_writes_go_layouts() {
        let t = parse_time("2026-10-06T07:08:09.25-03:30").expect("a time");
        assert_eq!(t.unix, 1_791_283_089);
        assert_eq!(
            format_time(&t, "Mon, 02 January 2006 3:04:05.000PM Z07:00 -0700 002"),
            "Tue, 06 October 2026 7:08:09.250AM -03:30 -0330 279"
        );
        let why = |s: &str| parse_time(s).expect_err("not a time");
        assert!(why("2026-02-30T00:00:00Z").ends_with(": day out of range"));
        assert!(why("2026-02-03").ends_with("cannot parse \"\" as \"T\""));
    }

    #[test]
    fn given_a_style_it_gives_the_codes_of_mgutz_ansi() {
        let codes = ["red", "green+bh", "208+u:blue+h", "reset", "off"].map(color_code);
        assert_eq!(
            codes,
            [
                "\x1b[0;31m",
                "\x1b[0;1;92m",
                "\x1b[0;4;38;5;208;104m",
                "\x1b[0m",
                ""
            ]
        );
    }

    #[test]
    fn given_ages_it_words_them_as_gh() {
        const HOUR: i64 = 3_600_000;
        let ages = [59_999, 60_000, HOUR * 23, HOUR * 24 * 45, HOUR * 24 * 800].map(time_ago);
        assert_eq!(
            ages,
            [
                "just now",
                "1 minute ago",
                "23 hours ago",
                "1 month ago",
                "2 years ago"
            ]
        );
    }
}
