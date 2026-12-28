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

/// Declares a part of the machine, from `$least` to 1, that the key `$key` sets.
macro_rules! share {
    ($(#[$doc:meta])* $name:ident, $key:literal, $least:literal, $default:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, JsonSchema)]
        #[serde(try_from = "f64", into = "f64")]
        #[schemars(extend("minimum" = $name::LEAST, "maximum" = 1))]
        pub struct $name(f64);

        impl $name {
            pub const LEAST: f64 = $least;

            /// Returns `value` as a share.
            ///
            /// # Errors
            ///
            /// Returns [`Error::Config`] when `value` is below [`Self::LEAST`], above 1, or not a number.
            pub fn new(value: f64) -> Result<Self> {
                checked($key, value, Self::LEAST).map(Self)
            }

            #[must_use]
            pub const fn get(self) -> f64 {
                self.0
            }
        }

        // A share is always finite, so equality is total.
        impl Eq for $name {}

        impl Default for $name {
            fn default() -> Self {
                Self($default)
            }
        }

        impl TryFrom<f64> for $name {
            type Error = Error;

            fn try_from(value: f64) -> Result<Self> {
                Self::new(value)
            }
        }

        impl From<$name> for f64 {
            fn from(share: $name) -> Self {
                share.0
            }
        }
    };
}

share!(
    /// A part of all CPU cores.
    CpuShare,
    "cpu_share",
    0.05,
    0.75
);
share!(
    /// A part of the physical memory.
    MemoryShare,
    "memory_share",
    0.1,
    0.5
);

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
