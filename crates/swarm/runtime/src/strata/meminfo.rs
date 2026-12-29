//! Reads the host's RAM from `/proc/meminfo`: how much is installed and how much it can still hand out.

use std::fs;

use egregore_contracts::error::{Error, Result};

const KIB_PER_MIB: u64 = 1024;
const KIB_PER_GIB: u64 = 1024 * 1024;

/// Returns `MemAvailable` from `/proc/meminfo` in whole GiB, rounded down.
///
/// # Errors
///
/// Returns [`Error::Io`] when `/proc/meminfo` cannot be read, or [`Error::Config`] when it has no readable
/// `MemAvailable` line.
pub fn mem_available_gib() -> Result<u64> {
    Ok(field_kib(&fs::read_to_string("/proc/meminfo")?, "MemAvailable")? / KIB_PER_GIB)
}

/// Returns `MemTotal` from `/proc/meminfo` in whole MiB, rounded down.
///
/// # Errors
///
/// Returns [`Error::Io`] when `/proc/meminfo` cannot be read, or [`Error::Config`] when it has no readable `MemTotal`
/// line.
pub(crate) fn mem_total_mib() -> Result<u64> {
    Ok(field_kib(&fs::read_to_string("/proc/meminfo")?, "MemTotal")? / KIB_PER_MIB)
}

fn field_kib(meminfo: &str, field: &str) -> Result<u64> {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix(field)?.strip_prefix(':'))
        .and_then(|rest| rest.trim().strip_suffix("kB"))
        .and_then(|kib| kib.trim().parse().ok())
        .ok_or_else(|| Error::Config(format!("/proc/meminfo has no readable {field} line")))
}

#[cfg(test)]
mod tests {
    use super::field_kib;
    #[cfg(target_os = "linux")]
    use super::{KIB_PER_GIB, KIB_PER_MIB, mem_available_gib, mem_total_mib};

    #[cfg(target_os = "linux")]
    #[test]
    fn the_installed_and_the_available_memory_are_those_of_proc_meminfo() {
        // Setup
        let read = |field| {
            let meminfo = std::fs::read_to_string("/proc/meminfo").expect("meminfo");
            field_kib(&meminfo, field).expect("a field")
        };
        let before = read("MemAvailable") / KIB_PER_GIB;

        // Execute
        let total = mem_total_mib();
        let available = mem_available_gib();

        // Assert
        let after = read("MemAvailable") / KIB_PER_GIB;
        assert_eq!(total.expect("MemTotal"), read("MemTotal") / KIB_PER_MIB);
        // Other processes change the available memory between the reads.
        let near = before.min(after).saturating_sub(1)..=before.max(after) + 1;
        let available = available.expect("MemAvailable");
        assert!(near.contains(&available), "{available} GiB, not within {near:?}");
    }

    #[test]
    fn each_field_of_meminfo_is_read_from_its_own_line() {
        // Setup
        let meminfo = "MemTotal:       32542512 kB\nMemFree:         3000000 kB\nMemAvailable:   12582911 kB\n";

        // Execute
        let read = ["MemTotal", "MemAvailable"].map(|field| field_kib(meminfo, field).ok());

        // Assert
        assert_eq!(read, [Some(32_542_512), Some(12_582_911)]);
    }

    #[test]
    fn meminfo_without_the_field_is_an_error() {
        // Execute
        let read = field_kib("MemTotal: 1 kB\n", "MemAvailable");

        // Assert
        assert!(read.is_err());
    }
}
