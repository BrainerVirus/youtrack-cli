//! --template: Go templates with gh's functions.

use crate::fault::{Fault, Result};
use crate::output::Io;

pub fn render(_doc: &[u8], _template: &str, _io: &Io) -> Result<Vec<u8>> {
    Err(Fault::Other("--template is not ported yet".into()))
}
