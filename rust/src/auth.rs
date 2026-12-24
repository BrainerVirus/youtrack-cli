//! `ytrack auth`: login, logout, status, switch, token and paths.

use crate::config::App;
use crate::fault::{Fault, Result};
use crate::flags::Parsed;

/// Runs the subcommand at `path`, e.g. "auth login".
pub fn run(_app: &App, path: &str, _p: &Parsed) -> Result<()> {
    Err(Fault::Other(format!("`ytrack {path}` is not ported yet")))
}
