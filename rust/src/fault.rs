//! Command failures and the exit codes they map to (gh's contract: 0, 1, 2, 4).

#[derive(Debug)]
pub enum Fault {
    /// Bad arguments or flags, with what was probably meant.
    Usage {
        msg: String,
        suggest: Vec<String>,
    },
    Auth(String),
    /// A non-2xx answer; `code` is YouTrack's "error".
    Api {
        status: u16,
        code: String,
        msg: String,
    },
    Other(String),
    /// The user stopped at a question.
    Cancelled,
    /// Only this exit code is left: the command already said what is wrong.
    Silent(u8),
}

pub type Result<T> = std::result::Result<T, Fault>;

pub fn usage<T>(msg: impl Into<String>) -> Result<T> {
    Err(Fault::Usage {
        msg: msg.into(),
        suggest: vec![],
    })
}

impl Fault {
    pub fn message(&self) -> &str {
        match self {
            Fault::Usage { msg, .. }
            | Fault::Auth(msg)
            | Fault::Api { msg, .. }
            | Fault::Other(msg) => msg,
            Fault::Cancelled => "cancelled",
            Fault::Silent(_) => "",
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self {
            Fault::Cancelled => 2,
            Fault::Silent(code) => *code,
            Fault::Auth(_) | Fault::Api { status: 401, .. } => 4,
            _ => 1,
        }
    }
}

/// "did you mean X or Y?" (a suggestion with a space is quoted), or "".
pub fn guidance(suggest: &[String]) -> String {
    if suggest.is_empty() {
        return String::new();
    }
    let quoted: Vec<String> = suggest
        .iter()
        .map(|s| {
            if s.contains(' ') {
                format!("'{s}'")
            } else {
                s.clone()
            }
        })
        .collect();
    format!("did you mean {}?", quoted.join(" or "))
}

/// Characters that Go escapes when it quotes: controls, blanks but the space, invisible format
/// characters and those for private use. Unassigned ones are not known here.
fn unprintable(c: char) -> bool {
    c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(c as u32, 0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2
            | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xE000..=0xF8FF
            | 0xFEFF | 0xFFF9..=0xFFFB | 0xFFFE..=0xFFFF | 0x110BD | 0x110CD | 0x1D173..=0x1D17A
            | 0xE0000..)
}

/// Go's %q for the text ytrack quotes in messages.
pub fn quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x0B' => out.push_str("\\v"),
            '\x0C' => out.push_str("\\f"),
            c if c.is_ascii_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if unprintable(c) && c as u32 > 0xFFFF => {
                out.push_str(&format!("\\U{:08x}", c as u32));
            }
            c if unprintable(c) => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_text_it_is_quoted_as_go_quotes_it() {
        let text = "a\u{7}\u{b}\u{c}\u{1}\u{7f}\u{85}\u{a0}\u{200b}\u{e0001}é日 \"\\";
        let want = r#""a\a\v\f\x01\x7f\u0085\u00a0\u200b\U000e0001é日 \"\\""#;
        assert_eq!(quoted(text), want);
    }
}
