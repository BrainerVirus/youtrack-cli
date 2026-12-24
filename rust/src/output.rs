//! JSON as Go's encoding/json writes it, tables and terminal styling.

use std::io::{IsTerminal, Write};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::config::env;
use crate::fault::{Fault, Result, quoted, usage};
use crate::flags::Parsed;
use crate::{jq, template};

pub fn print(b: &[u8]) -> Result<()> {
    std::io::stdout()
        .lock()
        .write_all(b)
        .map_err(|e| Fault::Other(format!("write /dev/stdout: {e}")))
}

/// The sorted, distinct --json fields; None without --json, --jq or --template.
pub fn json_fields(p: &Parsed) -> Result<Option<Vec<String>>> {
    if p.changed("jq") && p.changed("template") {
        return usage("cannot use `--jq` and `--template` together");
    }
    let known: Vec<String> = p
        .spec
        .notes
        .get("help:json-fields")
        .map(|s| s.split(',').map(String::from).collect())
        .unwrap_or_default();
    if !p.changed("json") {
        return Ok((p.changed("jq") || p.changed("template")).then_some(known));
    }
    let mut names = p.list("json").to_vec();
    if let Some(bad) = names.iter().find(|n| !known.contains(n)) {
        return usage(format!(
            "unknown JSON field: {}\nAvailable fields:\n  {}",
            quoted(bad),
            known.join("\n  ")
        ));
    }
    if names.is_empty() {
        return usage("flag needs an argument: --json");
    }
    names.sort();
    names.dedup();
    Ok(Some(names))
}

/// Writes a JSON document: filtered by --jq, formatted by --template, colored on a color terminal,
/// or as it is.
pub fn write_json(io: &Io, p: &Parsed, doc: &[u8]) -> Result<()> {
    // An empty expression is none, as in gh.
    if !p.text("jq").is_empty() {
        return jq::filter(doc, p.text("jq"), io);
    }
    if !p.text("template").is_empty() {
        return template::render(doc, p.text("template"), io);
    }
    if !io.color {
        return print_text(io, doc);
    }
    let mut rest = jq::Reader::new(doc);
    let mut out = String::new();
    while rest.peek().is_some() {
        let v = rest.value(0).map_err(Fault::Other)?;
        jq::prettify(&mut out, &v, "  ", true, jq::Escape::Go, 0);
        out.push('\n');
    }
    print(out.as_bytes())
}

/// Writes text as it is, with a line end on a terminal so the prompt starts on its own line.
pub fn print_text(io: &Io, text: &[u8]) -> Result<()> {
    print(text)?;
    if io.out_tty && !text.is_empty() && !text.ends_with(b"\n") {
        return print(b"\n");
    }
    Ok(())
}

/// Writes a JSON string; Go also escapes U+2028 and U+2029.
pub fn json_str(out: &mut Vec<u8>, s: &str) {
    if s.contains(['\u{2028}', '\u{2029}']) {
        let text = serde_json::to_string(s).unwrap_or_default();
        out.extend(
            text.replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029")
                .as_bytes(),
        );
    } else {
        // Writing a string to a Vec cannot fail.
        let _ = serde_json::to_writer(out, s);
    }
}

/// Epoch milliseconds as RFC 3339 in UTC, to the second.
pub fn rfc3339(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, sec) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        sec / 3600,
        sec / 60 % 60,
        sec % 60
    )
}

/// Drops control characters so server text cannot inject terminal escapes. In a table cell, tabs
/// and line breaks become spaces.
pub fn sanitize(s: &str, cell: bool) -> String {
    if !s.chars().any(char::is_control) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let text = if cell {
        s.to_string()
    } else {
        s.replace("\r\n", "\n")
    };
    for c in text.chars() {
        match c {
            '\n' | '\t' | '\r' if cell => out.push(' '),
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// What the process's streams can do.
pub struct Io {
    pub out_tty: bool,
    pub color: bool,
    pub err_color: bool,
    pub width: usize,
}

impl Io {
    pub fn system() -> Io {
        let (out_tty, err_tty) = (
            std::io::stdout().is_terminal(),
            std::io::stderr().is_terminal(),
        );
        let forced = !matches!(env("CLICOLOR_FORCE").as_str(), "" | "0");
        let allowed = std::env::var_os("NO_COLOR").is_none()
            && (env("CLICOLOR") != "0" || forced)
            && env("TERM") != "dumb";
        let width = if out_tty {
            terminal_size::terminal_size().map_or(80, |(w, _)| w.0.into())
        } else {
            80
        };
        Io {
            out_tty,
            color: allowed && (out_tty || forced),
            err_color: allowed && (err_tty || forced),
            width,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Style {
    Plain = 0,
    Bold = 1,
    Dim = 2,
    Red = 31,
    Green = 32,
    Yellow = 33,
    Accent = 36,
}

pub fn paint(on: bool, style: Style, s: &str) -> String {
    if !on || s.is_empty() || style == Style::Plain {
        return s.to_string();
    }
    format!("\x1b[{}m{s}\x1b[0m", style as u8)
}

const RESOLVED: &[&str] = &[
    "fixed",
    "done",
    "verified",
    "resolved",
    "closed",
    "completed",
    "complete",
    "won't fix",
    "wont fix",
    "duplicate",
    "obsolete",
    "can't reproduce",
    "cannot reproduce",
    "incomplete",
    "answered",
    "shipped",
    "released",
    "merged",
    "approved",
];
const OPEN: &[&str] = &[
    "open",
    "submitted",
    "in progress",
    "reopened",
    "to do",
    "todo",
    "new",
    "backlog",
    "in review",
    "review",
    "to verify",
    "waiting",
    "on hold",
    "pending",
    "investigating",
    "to be discussed",
    "in development",
    "development",
    "testing",
    "in testing",
];

pub fn state_style(name: &str, resolved: bool) -> Style {
    let n = name.trim().to_lowercase();
    match () {
        () if resolved || RESOLVED.contains(&n.as_str()) => Style::Green,
        () if OPEN.contains(&n.as_str()) => Style::Yellow,
        () => Style::Plain,
    }
}

pub fn priority_style(name: &str) -> Style {
    match name.trim().to_lowercase().as_str() {
        "critical" | "show-stopper" | "showstopper" | "blocker" | "urgent" | "highest" => {
            Style::Red
        }
        "major" | "high" => Style::Yellow,
        _ => Style::Plain,
    }
}

fn truncate(width: usize, s: &str) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    let tail = if width >= 5 { "..." } else { "" };
    let (mut out, mut used) = (String::new(), tail.len());
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > width {
            break;
        }
        used += w;
        out.push(c);
    }
    out.push_str(tail);
    if used < width {
        out.push(' ');
    }
    out
}

/// Aligned columns with a header on a terminal, tab-separated values otherwise.
pub struct Table<'a> {
    io: &'a Io,
    cols: usize,
    cells: Vec<(String, Style)>,
}

impl Table<'_> {
    pub fn new<'a>(io: &'a Io, headers: &[&str]) -> Table<'a> {
        let cells = if io.out_tty {
            headers
                .iter()
                .map(|h| (h.to_uppercase(), Style::Bold))
                .collect()
        } else {
            vec![]
        };
        Table {
            io,
            cols: headers.len(),
            cells,
        }
    }

    pub fn cell(&mut self, text: &str, style: Style) {
        self.cells.push((sanitize(text, true), style));
    }

    /// Column widths that fit the terminal, as go-gh's table printer computes them.
    fn widths(&self) -> Vec<usize> {
        let n = self.cols;
        let mut max = vec![0i64; n];
        for (i, (text, _)) in self.cells.iter().enumerate() {
            max[i % n] = max[i % n].max(text.width() as i64);
        }
        let mut width = vec![0i64; n];
        let room = self.io.width as i64 - 2 * (n as i64 - 1);
        if room > 0 {
            let per = room / n as i64;
            for c in 0..n {
                if max[c] < per {
                    width[c] = max[c];
                }
            }
        }
        let flex = width.iter().filter(|w| **w == 0).count() as i64;
        if flex > 0 {
            let per = (room - width.iter().sum::<i64>()) / flex;
            for c in 0..n {
                if width[c] == 0 {
                    width[c] = if max[c] < per { max[c] } else { per.max(0) };
                }
            }
        }
        let mut left = room - width.iter().sum::<i64>();
        for c in 0..n {
            if left <= 0 {
                break;
            }
            let add = left.min(max[c] - width[c]);
            width[c] += add;
            left -= add;
        }
        width.into_iter().map(|w| w.max(0) as usize).collect()
    }

    pub fn render(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let widths = if self.io.out_tty {
            self.widths()
        } else {
            vec![]
        };
        for (i, (text, style)) in self.cells.iter().enumerate() {
            let (c, last) = (i % self.cols, i % self.cols == self.cols - 1);
            if !self.io.out_tty {
                out.extend(text.as_bytes());
                out.push(if last { b'\n' } else { b'\t' });
                continue;
            }
            if c > 0 {
                out.extend(b"  ");
            }
            let mut text = truncate(widths[c], text);
            if !last {
                text.extend(std::iter::repeat_n(
                    ' ',
                    widths[c].saturating_sub(text.width()),
                ));
            }
            out.extend(paint(self.io.color, *style, &text).as_bytes());
            if last {
                out.push(b'\n');
            }
        }
        out
    }
}

pub fn time_ago(now_ms: i64, then_ms: i64) -> String {
    let mins = (now_ms - then_ms) / 60_000;
    let hours = mins / 60;
    let (n, unit) = match () {
        () if now_ms - then_ms < 60_000 => return "less than a minute ago".into(),
        () if mins < 60 => (mins, "minute"),
        () if hours < 24 => (hours, "hour"),
        () if hours < 720 => (hours / 24, "day"),
        () if hours < 8760 => (hours / 24 / 30, "month"),
        () => (hours / 8760, "year"),
    };
    format!("about {n} {unit}{} ago", if n == 1 { "" } else { "s" })
}
