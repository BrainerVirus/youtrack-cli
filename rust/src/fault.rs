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
            c if (c as u32) < 32 || c as u32 == 127 => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
