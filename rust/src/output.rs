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
        if rest.peek().is_some() {
            // go-gh puts a comma between documents too.
            out.push_str("\x1b[1;38m,\x1b[m");
        }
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
    pub in_tty: bool,
    pub out_tty: bool,
    pub color: bool,
    pub err_color: bool,
}

/// Lets a Windows console show colors, which older ones do only when asked.
#[cfg(windows)]
fn allow_colors() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, SetConsoleMode,
    };
    let out = std::io::stdout().as_raw_handle();
    let mut mode = 0;
    // SAFETY: `out` is this process's standard output, open until it ends, and `mode` outlives
    // both calls. A handle that is no console only makes them fail.
    unsafe {
        if GetConsoleMode(out, &mut mode) != 0 {
            SetConsoleMode(out, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}

impl Io {
    /// Whether questions may be asked: never from a pipe or a script.
    pub fn can_prompt(&self) -> bool {
        self.in_tty && self.out_tty
    }

    pub fn system() -> Io {
        let (out_tty, err_tty) = (
            std::io::stdout().is_terminal(),
            std::io::stderr().is_terminal(),
        );
        // gh's libraries, which the Go build used, treat any output as a terminal's with it.
        let pretend = !env("GH_FORCE_TTY").is_empty();
        let forced = !matches!(env("CLICOLOR_FORCE").as_str(), "" | "0");
        let allowed = std::env::var_os("NO_COLOR").is_none()
            && (env("CLICOLOR") != "0" || forced)
            && env("TERM") != "dumb";
        #[cfg(windows)]
        if out_tty && allowed {
            allow_colors();
        }
        let out_tty = out_tty || pretend;
        Io {
            in_tty: std::io::stdin().is_terminal(),
            out_tty,
            color: allowed && (out_tty || forced),
            err_color: allowed && (err_tty || forced),
        }
    }

    /// The width of the terminal, also when the output goes to a pipe; 80 without one.
    pub fn width(&self) -> usize {
        let spec = env("GH_FORCE_TTY");
        if let Some(w) = spec.parse().ok().filter(|w| *w > 0) {
            return w;
        }
        let own = std::io::stdout()
            .is_terminal()
            .then(|| terminal_size::terminal_size_of(std::io::stdout()))
            .unwrap_or_else(|| {
                let tty = if cfg!(windows) { "CONOUT$" } else { "/dev/tty" };
                terminal_size::terminal_size_of(std::fs::File::open(tty).ok()?)
            });
        let percent = spec.strip_suffix('%').and_then(|p| p.parse().ok());
        let width = own.map_or(0, |(w, _)| usize::from(w.0));
        match width * percent.filter(|p| *p > 0).unwrap_or(100) / 100 {
            0 => 80,
            w => w,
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

/// Splits text into characters and whether each belongs to a terminal escape sequence.
fn visible(s: &str) -> impl Iterator<Item = (char, bool)> {
    enum At {
        Text,
        Escape,
        /// ESC [ up to a final letter.
        Control,
        /// ESC ] up to BEL or ESC \\.
        System,
        Closing,
    }
    let mut at = At::Text;
    s.chars().map(move |c| {
        let shown = matches!(at, At::Text) && c != '\x1b';
        at = match (&at, c) {
            (At::Text | At::Control, '\x1b') => At::Escape,
            (At::Escape, '[') => At::Control,
            (At::Escape, ']') => At::System,
            (At::System, '\x1b') => At::Closing,
            (At::Control, '@'..='~')
            | (At::System, '\x07')
            | (At::Escape | At::Closing | At::Text, _) => At::Text,
            (At::Control, _) => At::Control,
            (At::System, _) => At::System,
        };
        (c, shown)
    })
}

/// The columns text takes on a terminal: those of its widest line, without escape sequences.
pub fn display_width(s: &str) -> usize {
    // unicode-width counts one column for these; Go, none.
    let hidden = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    if !s.contains(hidden) {
        return s.width();
    }
    let plain: String = visible(s)
        .filter(|(c, shown)| *shown && (*c == '\n' || !hidden(*c)))
        .map(|(c, _)| c)
        .collect();
    plain
        .split('\n')
        .map(UnicodeWidthStr::width)
        .max()
        .unwrap_or(0)
}

/// Shortens text to a width, ending in "..." when there is room; a cut color is reset.
pub fn truncate(width: usize, s: &str) -> String {
    if display_width(s) <= width {
        return s.to_string();
    }
    let tail = if width >= 5 { "..." } else { "" };
    let (mut out, mut used) = (String::new(), tail.len());
    // The style in force where the text is cut.
    let mut sequence = String::new();
    let mut styled = false;
    for (c, shown) in visible(s) {
        if shown {
            used += c.width().unwrap_or(0);
            if used > width {
                break;
            }
        } else {
            sequence.push(c);
            if c == 'm' {
                styled = !sequence.ends_with("[0m");
                sequence.clear();
            }
        }
        out.push(c);
    }
    out.push_str(tail);
    if styled {
        out.push_str("\x1b[0m");
    }
    if display_width(&out) < width {
        out.push(' ');
    }
    out
}

/// Column widths that fit a terminal, as go-gh's table printer computes them.
pub fn column_widths(longest: &[usize], width: usize) -> Vec<usize> {
    let n = longest.len();
    let max: Vec<i64> = longest.iter().map(|w| *w as i64).collect();
    let mut own = vec![0i64; n];
    let room = width as i64 - 2 * (n as i64 - 1);
    if n > 0 && room > 0 {
        let per = room / n as i64;
        for c in 0..n {
            if max[c] < per {
                own[c] = max[c];
            }
        }
    }
    let flex = own.iter().filter(|w| **w == 0).count() as i64;
    if flex > 0 {
        let per = (room - own.iter().sum::<i64>()) / flex;
        for c in 0..n {
            if own[c] == 0 {
                own[c] = if max[c] < per { max[c] } else { per.max(0) };
            }
        }
    }
    let mut left = room - own.iter().sum::<i64>();
    for c in 0..n {
        if left <= 0 {
            break;
        }
        let add = left.min(max[c] - own[c]);
        own[c] += add;
        left -= add;
    }
    own.into_iter().map(|w| w.max(0) as usize).collect()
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

    fn widths(&self) -> Vec<usize> {
        let mut longest = vec![0; self.cols];
        for (i, (text, _)) in self.cells.iter().enumerate() {
            longest[i % self.cols] = text.width().max(longest[i % self.cols]);
        }
        column_widths(&longest, self.io.width())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_wide_or_colored_text_it_truncates_by_what_is_shown() {
        assert_eq!(truncate(5, "abcdef"), "ab...");
        assert_eq!(truncate(3, "abcdef"), "abc");
        assert_eq!(truncate(6, "日本語テキスト"), "日... ");
        assert_eq!(truncate(5, "\x1b[31mabcdef\x1b[0m"), "\x1b[31mab...\x1b[0m");
        assert_eq!(display_width("\x1b]8;;http://x\x1b\\ab\x1b]8;;\x1b\\"), 2);
    }

    #[test]
    fn given_a_narrow_terminal_it_shares_the_room_between_long_columns() {
        assert_eq!(column_widths(&[5, 10], 80), [5, 10]);
        assert_eq!(column_widths(&[5, 100, 100], 40), [5, 16, 15]);
    }
}
