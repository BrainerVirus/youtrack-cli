//! `ytrack doctor`: checks of the install, configuration, hosts and agent skill.

use crate::config::App;
use crate::fault::{Fault, Result};
use crate::flags::Parsed;

/// Runs the command at `path`.
pub fn run(_app: &App, path: &str, _p: &Parsed) -> Result<()> {
    Err(Fault::Other(format!("`ytrack {path}` is not ported yet")))
}
