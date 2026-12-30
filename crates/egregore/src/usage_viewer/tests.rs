use egregore_contracts::SwarmRuntimeState as _;
use egregore_contracts::usage::{AllowanceLimit, HarnessUsage, LimitWindow};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_swarm_core::InMemorySwarmState;
use oneironautics::usage::RoleOutput;

use super::UsageSources;
use crate::live_machine::Live;

const NOW: u64 = 1_000;

fn sources(config: &str, output: &[(&str, &str, u64)]) -> UsageSources {
    let output = output
        .iter()
        .map(|(harness, role, output_tokens)| RoleOutput {
            harness: (*harness).to_owned(),
            role: (*role).to_owned(),
            output_tokens: *output_tokens,
        })
        .collect();
    UsageSources {
        config: Live::new(DaemonConfig::parse(config).expect("machine config")),
        state: InMemorySwarmState::new(),
        output: Live::new(output),
    }
}

fn ids(sources: &UsageSources) -> Vec<String> {
    sources.harnesses(NOW).expect("usage").into_iter().map(|usage| usage.id).collect()
}

/// Returns the role, archon, and tokens of each entry of `usage`.
fn tokens(usage: &HarnessUsage) -> Vec<(&str, Option<&str>, u64)> {
    usage.tokens.iter().map(|tokens| (&*tokens.role, tokens.archon.as_deref(), tokens.output)).collect()
}

#[test]
fn a_harness_is_listed_when_a_role_or_an_archon_runs_on_it_or_when_it_was_used_and_not_otherwise() {
    // Setup
    let claude = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";
    let slots = |role: &str, harness: &str| {
        format!("[[role_slots]]\nrole = \"{role}\"\nharness = \"{harness}\"\ndaytime_slots = 1\nnighttime_slots = 1\n")
    };
    let all_on_claude = format!(
        "{claude}[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n[archons.herald]\n{}{}",
        slots("spec", "claude"),
        slots("implementation", "claude"),
    );

    // Execute
    let role = ids(&sources(claude, &[]));
    let unassigned = ids(&sources(&format!("{all_on_claude}{}", slots("herald", "claude")), &[]));
    let used = ids(&sources(claude, &[("pi", "other", 4)]));
    let archon = ids(&sources(&format!("{all_on_claude}{}", slots("herald", "pi")), &[]));

    // Assert
    assert_eq!(role, ["claude"]);
    assert_eq!(used, ["claude", "pi"]);
    assert_eq!(unassigned, ["claude"]);
    assert_eq!(archon, ["claude", "pi"]);
}

#[test]
fn a_harness_that_is_turned_off_is_listed_only_when_it_was_used_whatever_slots_a_role_has_on_it() {
    // Setup
    let config = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
                  [harnesses.pi]\ndaytime_slots = 0\nnighttime_slots = 0\n\
                  [[role_slots]]\nrole = \"spec\"\nharness = \"pi\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

    // Execute
    let unused = ids(&sources(config, &[]));
    let used = ids(&sources(config, &[("pi", "spec", 4)]));

    // Assert
    assert_eq!(unused, ["claude"]);
    assert_eq!(used, ["claude", "pi"]);
}

#[test]
fn configured_roles_that_wrote_nothing_come_first_and_the_rest_keep_the_order_of_their_amounts() {
    // Setup
    let config = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n[archons.herald]\n[archons.smith]\n";
    let output = [
        ("claude", "implement", 900),
        ("claude", "archon:herald", 50),
        ("claude", "ci-repair", 40),
        ("claude", "archon:retired", 30),
        ("pi", "other", 5),
    ];

    // Execute
    let usages = sources(config, &output).harnesses(NOW).expect("usage");

    // Assert
    let claude = tokens(&usages[0]);
    let (silent, wrote) = claude.split_at(claude.len() - 4);
    assert!(silent.iter().all(|(_, _, output)| *output == 0), "{silent:?}");
    assert!(silent.contains(&("spec", None, 0)) && silent.contains(&("archon", Some("smith"), 0)), "{silent:?}");
    assert_eq!(
        wrote,
        [
            ("implementation", None, 900),
            ("archon", Some("herald"), 50),
            ("ci-repair", None, 40),
            ("archon", Some("retired"), 30),
        ]
    );
}

#[test]
fn a_harness_has_its_own_limits_that_have_not_reset_and_its_own_running_cooldowns() {
    // Setup
    let sources = sources("", &[("claude", "other", 1), ("pi", "other", 1)]);
    let limit = |window, resets_at| AllowanceLimit { window, group: None, used_percent: 62, resets_at };
    let week = limit(LimitWindow::Week, Some(NOW + 1));
    sources
        .state
        .set_allowance("claude", vec![limit(LimitWindow::FiveHour, Some(NOW)), week.clone()])
        .expect("allowance");
    sources.state.set_harness_cooldown("pi", NOW + 60).expect("harness cooldown");
    sources.state.set_model_cooldown("claude", "fable", NOW + 30).expect("model cooldown");

    // Execute
    let usages = sources.harnesses(NOW).expect("usage");

    // Assert
    let [claude, pi] = &usages[..] else { panic!("two harnesses, got {usages:?}") };
    let ends = |usage: &HarnessUsage| -> Vec<(Option<String>, u64)> {
        usage.cooldowns.iter().map(|cooldown| (cooldown.model.clone(), cooldown.until)).collect()
    };
    assert_eq!(claude.limits, [week]);
    assert_eq!(ends(claude), [(Some("fable".to_owned()), NOW + 30)]);
    assert_eq!(pi.limits, []);
    assert_eq!(ends(pi), [(None, NOW + 60)]);
}
