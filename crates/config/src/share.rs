//! The parts of this machine's CPU and memory that agents may use, as `cpu_share` and `memory_share` set them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Returns `value` when it is a part of the machine from `least` to all of it, or an error that names `key`.
fn checked(key: &str, value: f64, least: f64) -> Result<f64> {
    if (least..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err(Error::Config(format!("{key} must be from {least} to 1, got {value}")))
    }
}

/// A part of all CPU cores, from [`Self::LEAST`] to 1.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(try_from = "f64", into = "f64")]
#[schemars(extend("minimum" = CpuShare::LEAST, "maximum" = 1))]
pub struct CpuShare(f64);

impl CpuShare {
    pub const LEAST: f64 = 0.05;

    /// Returns `value` as a share of all cores.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `value` is below [`Self::LEAST`], above 1, or not a number.
    pub fn new(value: f64) -> Result<Self> {
        checked("cpu_share", value, Self::LEAST).map(Self)
    }

    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

/// A part of the physical memory, from [`Self::LEAST`] to 1.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(try_from = "f64", into = "f64")]
#[schemars(extend("minimum" = MemoryShare::LEAST, "maximum" = 1))]
pub struct MemoryShare(f64);

impl MemoryShare {
    pub const LEAST: f64 = 0.1;

    /// Returns `value` as a share of the physical memory.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `value` is below [`Self::LEAST`], above 1, or not a number.
    pub fn new(value: f64) -> Result<Self> {
        checked("memory_share", value, Self::LEAST).map(Self)
    }

    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

// Both types hold only finite values, so equality is total.
impl Eq for CpuShare {}
impl Eq for MemoryShare {}

impl Default for CpuShare {
    fn default() -> Self {
        Self(0.75)
    }
}

impl Default for MemoryShare {
    fn default() -> Self {
        Self(0.5)
    }
}

impl TryFrom<f64> for CpuShare {
    type Error = Error;

    fn try_from(value: f64) -> Result<Self> {
        Self::new(value)
    }
}

impl TryFrom<f64> for MemoryShare {
    type Error = Error;

    fn try_from(value: f64) -> Result<Self> {
        Self::new(value)
    }
}

impl From<CpuShare> for f64 {
    fn from(share: CpuShare) -> Self {
        share.0
    }
}

impl From<MemoryShare> for f64 {
    fn from(share: MemoryShare) -> Self {
        share.0
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{CpuShare, MemoryShare};
    use crate::machine::DaemonConfig;

    proptest! {
        #[test]
        fn a_share_loads_exactly_when_it_is_in_range(value in -0.5_f64..1.5) {
            // Execute
            let cpu = DaemonConfig::parse(&format!("cpu_share = {value:?}\n"));
            let memory = DaemonConfig::parse(&format!("memory_share = {value:?}\n"));

            // Assert
            prop_assert_eq!(cpu.is_ok(), (0.05..=1.0).contains(&value), "{}", value);
            prop_assert_eq!(memory.is_ok(), (0.1..=1.0).contains(&value), "{}", value);
        }
    }

    #[test]
    fn a_whole_share_and_both_bounds_load_and_a_value_that_is_not_a_number_is_refused_by_name() {
        // Setup
        let loaded = ["cpu_share = 1", "cpu_share = 0.05", "cpu_share = 1.0", "memory_share = 0.1", "memory_share = 1"];

        // Execute
        let refused = DaemonConfig::parse("memory_share = nan\n").expect_err("nan").to_string();
        let bound = (CpuShare::new(CpuShare::LEAST), MemoryShare::new(MemoryShare::LEAST));

        // Assert
        for text in loaded {
            assert!(DaemonConfig::parse(text).is_ok(), "{text}");
        }
        assert!(refused.contains("memory_share must be from 0.1 to 1, got NaN"), "{refused}");
        assert!(bound.0.is_ok() && bound.1.is_ok());
    }
}
