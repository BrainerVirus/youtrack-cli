//! `ytrack api`.

use crate::config::App;
use crate::fault::{Fault, Result};
use crate::flags::Parsed;

pub fn run(_app: &App, _p: &Parsed) -> Result<()> {
    Err(Fault::Other("`ytrack api` is not ported yet".into()))
}
