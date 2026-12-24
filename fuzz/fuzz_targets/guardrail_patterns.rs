//! Fuzzes guardrail pattern files. The first line is the path to match and the rest is the pattern file.

#![no_main]

use std::hint::black_box;
use std::path::Path;

use egregore_contracts::guardrails::{covers, listed_patterns};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let (path, content) = text.split_once('\n').unwrap_or((text, ""));
    for pattern in listed_patterns(content) {
        assert!(!pattern.is_empty() && !pattern.starts_with('#'), "{pattern:?} is not a pattern");
        black_box(covers(pattern, Path::new(path)));
    }
});
