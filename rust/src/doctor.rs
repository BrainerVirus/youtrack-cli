//! `ytrack doctor`: checks of the install, configuration, hosts and agent skill.

use crate::config::App;
use crate::fault::{Fault, Result};
use crate::flags::Parsed;

/// The checks for `ytrack feedback`: the report as `ytrack doctor --json` prints it, and the logins
/// and full names the checks saw, which are only for scrubbing.
pub struct Report {
    pub json: String,
    pub people: Vec<String>,
}

/// Stands in until the checks are ported: a report without any.
pub fn report(_app: &App) -> Report {
    Report {
        json: "{\n  \"checks\": [],\n  \"overall\": \"pass\"\n}\n".into(),
        people: vec![],
    }
}

/// Runs the command at `path`.
pub fn run(_app: &App, path: &str, _p: &Parsed) -> Result<()> {
    Err(Fault::Other(format!("`ytrack {path}` is not ported yet")))
}
