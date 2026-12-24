//! `ytrack project fields`: a project's custom fields and the values they take.

use crate::config::App;
use crate::fault::{Fault, Result};
use crate::flags::Parsed;

/// Runs the command at `path`.
pub fn run(_app: &App, path: &str, _p: &Parsed) -> Result<()> {
    Err(Fault::Other(format!("`ytrack {path}` is not ported yet")))
}
