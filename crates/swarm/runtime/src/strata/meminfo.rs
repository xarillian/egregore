//! Reads how much RAM the host can still hand out.

use std::fs;

use egregore_contracts::error::{Error, Result};

const KIB_PER_GIB: u64 = 1024 * 1024;

/// Returns `MemAvailable` from `/proc/meminfo` in whole GiB, rounded down.
///
/// # Errors
///
/// Returns [`Error::Io`] when `/proc/meminfo` cannot be read, or [`Error::Config`] when it has no readable
/// `MemAvailable` line.
pub fn mem_available_gib() -> Result<u64> {
    parse_mem_available_gib(&fs::read_to_string("/proc/meminfo")?)
}

fn parse_mem_available_gib(meminfo: &str) -> Result<u64> {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|rest| rest.trim().strip_suffix("kB"))
        .and_then(|kib| kib.trim().parse::<u64>().ok())
        .map(|kib| kib / KIB_PER_GIB)
        .ok_or_else(|| Error::Config("/proc/meminfo has no readable MemAvailable line".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::parse_mem_available_gib;

    #[test]
    fn mem_available_rounds_down_to_whole_gib() {
        // Setup
        let meminfo = "MemTotal:       32542512 kB\nMemFree:         3000000 kB\nMemAvailable:   12582911 kB\n";

        // Execute
        let gib = parse_mem_available_gib(meminfo).expect("parsed");

        // Assert
        assert_eq!(gib, 11);
    }

    #[test]
    fn meminfo_without_mem_available_is_an_error() {
        // Execute
        let parsed = parse_mem_available_gib("MemTotal: 1 kB\n");

        // Assert
        assert!(parsed.is_err());
    }
}
