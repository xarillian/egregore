//! Encodes values for URLs.

use std::fmt::Write as _;

/// Percent-encodes a single URL path segment, leaving unreserved URI characters untouched.
#[must_use]
pub fn encode_path_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _res = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}
