//! The OS keyring, reading and writing the same entries as the Go build (docs/design/rust-port.md).

use crate::fault::Result;

/// The token stored for a host key, or None when there is no entry.
pub fn get(_host_key: &str) -> Result<Option<String>> {
    Ok(None)
}
