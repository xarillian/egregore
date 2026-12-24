//! Fuzzes the machine config parser.

#![no_main]

use egregore_config::machine::DaemonConfig;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    drop(DaemonConfig::parse(text));
});
