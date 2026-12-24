//! Go's regexp: RE2 syntax, the leftmost match, the first alternative, linear time.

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
