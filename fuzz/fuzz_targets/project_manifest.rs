//! Fuzzes the project manifest parser.

#![no_main]

use egregore_config::config::ProjectConfig;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    drop(ProjectConfig::parse(text));
});
