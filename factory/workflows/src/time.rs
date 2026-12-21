//! The local-hour helper the daemon schedules by.

/// Returns the local hour (`0..24`) in `America/Regina` (UTC-6) for `epoch_secs`.
#[must_use]
pub fn regina_hour(epoch_secs: u64) -> u8 {
    u8::try_from((epoch_secs.saturating_sub(6 * 3600) / 3600) % 24).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::regina_hour;

    #[test]
    fn regina_hour_subtracts_six_hours_from_utc() {
        // 2026-12-07T00:00:00Z is 18:00 on 2026-12-06 in America/Regina.
        assert_eq!(regina_hour(1_796_601_600), 18);
    }
}
