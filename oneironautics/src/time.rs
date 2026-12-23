//! The clock behind memory's RFC 3339 timestamps.

use std::time::{SystemTime, UNIX_EPOCH};

use egregore_contracts::time::rfc3339_utc;

use crate::error::{Error, Result};

/// Formats the current UTC time as `YYYY-MM-DDTHH:MM:SSZ`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if the system clock is before the Unix epoch or past the year 9999.
pub fn now_iso() -> Result<String> {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| Error::Validation(format!("system clock before epoch: {err}")))?;
    Ok(rfc3339_utc(since_epoch.as_secs())?)
}

#[cfg(test)]
mod tests {
    use super::now_iso;

    #[test]
    fn now_is_a_utc_timestamp_to_the_second() {
        // Execute
        let now = now_iso().expect("now");

        // Assert
        assert!(now.as_str() > "2026-12-01T00:00:00Z");
        assert_eq!((now.len(), now.ends_with('Z')), (20, true));
    }
}
