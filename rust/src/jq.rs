//! --jq: filters JSON as gh does with gojq.

use crate::fault::{Fault, Result};
use crate::output::Io;

pub fn filter(_doc: &[u8], _expr: &str, _io: &Io) -> Result<Vec<u8>> {
    Err(Fault::Other("--jq is not ported yet".into()))
}
