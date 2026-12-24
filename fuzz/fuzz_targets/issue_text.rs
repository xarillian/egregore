//! Fuzzes the parsers of issue bodies and specs.

#![no_main]

use egregore_factory_rules::spec::check_spec_alignment;
use egregore_factory_rules::triage::issue_rules::open_entries;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|body: &str| {
    for entry in open_entries(body) {
        assert!(body.contains(entry), "{entry:?} is not in the body");
    }

    let unwritten = check_spec_alignment(body, "");
    assert_eq!(unwritten.missing_criteria, unwritten.acceptance_criteria);

    let restated = check_spec_alignment(body, body);
    assert!(
        restated.missing_criteria.is_empty(),
        "a spec that repeats the issue misses {:?}",
        restated.missing_criteria
    );
});
