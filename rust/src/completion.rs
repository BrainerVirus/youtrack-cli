//! `ytrack completion` and the `__complete` commands its scripts call.

use crate::config::App;
use crate::fault::{Fault, Result};
use crate::flags::Parsed;

/// Runs the command at `path`.
pub fn run(_app: &App, path: &str, _p: &Parsed) -> Result<()> {
    Err(Fault::Other(format!("`ytrack {path}` is not ported yet")))
}

/// Answers a completion script's request, whose words are not parsed as a command line.
pub fn complete(_app: &App, _words: &[String], _descriptions: bool) -> Result<()> {
    Err(Fault::Other("`ytrack __complete` is not ported yet".into()))
}
