//! Fuzzes the search for attribution in a commit message.

#![no_main]

use egregore_factory_rules::attribution::attribution_lines;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|message: &str| {
    for line in attribution_lines(message) {
        assert!(message.contains(line), "{line:?} is not in the message");
    }
});
