//! Fuzzes the filter on shell output.

#![no_main]

use egregore_harness_env::output_filter::filter_shell_output;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|output: &str| {
    if let Some(filtered) = filter_shell_output(output) {
        assert!(filtered.removed_lines() <= output.split('\n').count());
        assert!(!filtered.text().contains('\x1b'), "an escape sequence is left in {:?}", filtered.text());
    }
});
