use egregore_contracts::{ContextLimit, DEFAULT_CONTEXT_LIMIT};

use crate::context_limit::require_pi_window;
use crate::machine::DaemonConfig;
use crate::roles::Role;

const HARNESS_NAMES: [&str; 3] = ["claude", "antigravity", "pi"];

/// Returns a `[harnesses.<name>]` table with `extra` lines.
fn harness(name: &str, extra: &str) -> String {
    format!("[harnesses.{name}]\ndaytime_slots = 1\nnighttime_slots = 1\n{extra}\n")
}

/// Returns a `[[role_slots]]` entry of `role` on `harness` with `extra` lines.
fn role_slot(role: &str, harness: &str, extra: &str) -> String {
    format!(
        "[[role_slots]]\nrole = \"{role}\"\nharness = \"{harness}\"\ndaytime_slots = 1\nnighttime_slots = 1\n{extra}\n"
    )
}

fn parse(text: &str) -> DaemonConfig {
    DaemonConfig::parse(text).expect(text)
}

fn refusal(text: &str) -> String {
    DaemonConfig::parse(text).expect_err(text).to_string()
}

#[test]
fn with_no_context_limit_every_role_the_aeon_and_an_archon_take_400000_on_each_harness() {
    // Setup
    let harnesses: String = HARNESS_NAMES.map(|name| harness(name, "")).concat();
    let config = parse(&format!("{harnesses}[aeon]\n[archons.smith]\n"));

    // Execute
    let slot_roles = Role::SLOT_HOLDING.map(|role| config.role_pool(&role));
    let aeon = config.aeon_chain();
    let archon = config.archon_chain("smith");

    // Assert
    for pool in slot_roles {
        let limits: Vec<u64> = pool.iter().map(|entry| entry.context_limit.tokens()).collect();
        assert_eq!(limits, [400_000; 3]);
    }
    assert!(!aeon.is_empty());
    assert!(aeon.iter().all(|candidate| candidate.context_limit.tokens() == 400_000), "{aeon:?}");
    let archon: Vec<u64> = archon.iter().map(|candidate| candidate.context_limit.tokens()).collect();
    assert_eq!(archon, [400_000; 3]);
}

#[test]
fn an_entry_limit_wins_over_the_archons_which_wins_over_the_harnesss() {
    // Setup
    let base = harness("claude", "context_limit = 300000");
    let entry = role_slot("smith", "claude", "context_limit = 120000");
    let plain_entry = role_slot("smith", "claude", "");
    let archon = "[archons.smith]\ncontext_limit = 200000\n";
    let cases = [
        format!("{base}{archon}{entry}"),
        format!("{base}{archon}{plain_entry}"),
        format!("{base}[archons.smith]\n{plain_entry}"),
        format!("{}[archons.smith]\n{plain_entry}", harness("claude", "")),
    ];

    // Execute
    let limits = cases.map(|text| parse(&text).archon_chain("smith")[0].context_limit.tokens());

    // Assert
    assert_eq!(limits, [120_000, 200_000, 300_000, DEFAULT_CONTEXT_LIMIT]);
}

#[test]
fn the_aeons_default_chain_takes_each_harness_tables_limit() {
    // Setup
    let config = parse(&format!("{}[aeon]\n", harness("claude", "context_limit = 250000")));

    // Execute
    let limits: Vec<(String, u64)> = config
        .aeon_chain()
        .into_iter()
        .map(|candidate| (candidate.harness, candidate.context_limit.tokens()))
        .collect();

    // Assert
    let expected = [("antigravity", DEFAULT_CONTEXT_LIMIT), ("claude", 250_000), ("claude", 250_000)];
    assert_eq!(limits, expected.map(|(harness, limit)| (harness.to_owned(), limit)));
}

#[test]
fn a_limit_outside_what_the_harness_or_model_accepts_is_refused_with_its_key_and_range() {
    // Setup: the harness, its default model, the limit, the accepted range, and the fix the refusal offers.
    const KEY_ONLY: &str = "Change it to a value in that range";
    const OR_ENTRY: &str = "or set context_limit in that range on the [[role_slots]] entry";
    let haiku = "default_model = \"claude-haiku-4-5-20251001\"";
    let opus = "default_model = \"claude-opus-4-5[1m]\"";
    let cases = [
        ("claude", "", 99_999, "100000 to 1000000", KEY_ONLY),
        ("claude", "", 1_000_001, "100000 to 1000000", KEY_ONLY),
        ("pi", "", 49_999, "50000 to 1000000", KEY_ONLY),
        ("pi", "", 1_000_001, "50000 to 1000000", KEY_ONLY),
        ("antigravity", "", 49_999, "50000 to 1000000", KEY_ONLY),
        ("antigravity", "", 1_000_001, "50000 to 1000000", KEY_ONLY),
        ("claude", haiku, 300_000, "100000 to 200000", OR_ENTRY),
        ("claude", opus, 200_001, "100000 to 200000", OR_ENTRY),
    ];

    // Execute
    let refusals = cases.map(|(name, model, limit, range, fix)| {
        let text = harness(name, &format!("{model}\ncontext_limit = {limit}"));
        (refusal(&text), format!("harnesses.{name}.context_limit is {limit}"), range, fix)
    });

    // Assert
    for (refusal, key, range, fix) in refusals {
        assert!(refusal.contains(&key) && refusal.contains(range), "{refusal}");
        assert!(refusal.contains(fix), "{refusal}");
    }
}

#[test]
fn an_entry_and_an_archon_limit_are_refused_by_their_own_keys() {
    // Setup
    let claude = harness("claude", "default_model = \"sonnet\"");
    let entry =
        format!("{claude}{}", role_slot("spec", "claude", "model = \"claude-haiku-4-5\"\ncontext_limit = 200001"));
    let archon = format!("{claude}[archons.smith]\ncontext_limit = 99999\n");

    // Execute
    let (entry, archon) = (refusal(&entry), refusal(&archon));

    // Assert
    assert!(entry.contains("context_limit of the [[role_slots]] entry for role spec on claude"), "{entry}");
    assert!(entry.contains("claude-haiku-4-5 on claude accepts 100000 to 200000"), "{entry}");
    assert!(archon.contains("archons.smith.context_limit is 99999"), "{archon}");
}

#[test]
fn the_edges_of_a_range_and_an_unwritten_default_above_a_models_window_are_accepted() {
    // Setup
    let haiku = "default_model = \"claude-haiku-4-5\"";
    let accepted = [
        harness("claude", "context_limit = 100000"),
        harness("claude", &format!("{haiku}\ncontext_limit = 200000")),
        harness("claude", haiku),
        harness("claude", "context_limit = 1000000"),
        harness("pi", "context_limit = 50000"),
    ];

    // Execute
    let loaded = accepted.map(|text| DaemonConfig::parse(&text).map(drop));

    // Assert
    for result in loaded {
        assert!(result.is_ok(), "{result:?}");
    }
}

#[test]
fn a_harness_limit_is_checked_against_each_entry_that_inherits_it() {
    // Setup
    let claude = harness("claude", "default_model = \"sonnet\"\ncontext_limit = 400000");
    let haiku = "model = \"claude-haiku-4-5\"";
    let inheriting = format!("{claude}{}", role_slot("spec", "claude", haiku));
    let overriding = format!("{claude}{}", role_slot("spec", "claude", &format!("{haiku}\ncontext_limit = 150000")));

    // Execute
    let refused = refusal(&inheriting);
    let accepted = DaemonConfig::parse(&overriding);

    // Assert
    assert!(refused.contains("harnesses.claude.context_limit is 400000"), "{refused}");
    assert!(accepted.is_ok(), "{accepted:?}");
}

#[test]
fn an_archons_limit_is_checked_against_the_model_of_its_role_slot() {
    // Setup
    let text = format!(
        "{}[archons.smith]\ncontext_limit = 300000\n{}",
        harness("claude", ""),
        role_slot("smith", "claude", "model = \"claude-haiku-4-5\"")
    );

    // Execute
    let refusal = refusal(&text);

    // Assert
    assert!(refusal.contains("archons.smith.context_limit is 300000"), "{refusal}");
    assert!(refusal.contains("claude-haiku-4-5 on claude accepts 100000 to 200000"), "{refusal}");
}

#[test]
fn a_pi_limit_is_accepted_from_50000_to_the_window_pi_reports_and_never_above_1000000() {
    // Setup: the written limit, the window, and the range a refusal names.
    let cases = [
        (50_000, 272_000, None),
        (272_000, 272_000, None),
        (272_001, 272_000, Some("50000 to 272000")),
        (49_999, 272_000, Some("50000 to 272000")),
        (1_000_001, 2_000_000, Some("50000 to 1000000")),
    ];

    for (tokens, window, expected) in cases {
        let limit = ContextLimit::Set { tokens, key: "harnesses.pi.context_limit".to_owned() };

        // Execute
        let refusal = require_pi_window(&limit, "gpt-6-sol", window).err().map(|err| err.to_string());

        // Assert
        assert_eq!(refusal.is_some(), expected.is_some(), "{tokens} of {window}: {refusal:?}");
        assert!(refusal.zip(expected).is_none_or(|(refusal, range)| refusal.contains(range)), "{tokens}");
    }
}
