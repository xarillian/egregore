use std::path::Path;

use super::{Setting, Source, effective};
use crate::archon_files::{ArchonFiles, MachineText};
use crate::error::Result;
use crate::migration::ConfigFile;

fn setting<'a>(settings: &'a [Setting], key: &str) -> Option<&'a Setting> {
    settings.iter().find(|setting| setting.key == key)
}

fn pools(text: &str) -> Result<Vec<Setting>> {
    super::pools(MachineText { text, archons: &ArchonFiles::none(Path::new("config.toml")) })
}

const MACHINE: &str = r#"poll_interval_secs = 60

[projects."acme/app"]
path = "/srv/app"

[harnesses.claude]
daytime_slots = 2
nighttime_slots = 3
default_model = "opus"

[harnesses.pi]
daytime_slots = 1
nighttime_slots = 1

[aeon]
effort = "low"

[[role_slots]]
role = "aeon"
harness = "claude"
model = "sonnet"
daytime_slots = 1
nighttime_slots = 1
"#;

#[test]
fn a_set_key_names_its_line_and_a_left_out_key_its_default() {
    // Execute
    let settings = effective(ConfigFile::Machine, MACHINE).expect("settings");

    // Assert
    let poll = setting(&settings, "poll_interval_secs").expect("poll interval");
    assert_eq!((poll.value.as_str(), poll.source), ("60", Source::Line(1)));
    let cooldown = setting(&settings, "default_cooldown_minutes").expect("cooldown");
    assert_eq!((cooldown.value.as_str(), cooldown.source), ("30", Source::Default));
    let path = setting(&settings, "projects.\"acme/app\".path").expect("project path");
    assert_eq!((path.value.as_str(), path.source), ("\"/srv/app\"", Source::Line(4)));
    let stall = setting(&settings, "harnesses.claude.stall_minutes").expect("stall minutes");
    assert_eq!(stall.source, Source::Default, "each named table gets its own defaults");
    let watch = setting(&settings, "aeon.watch_minutes").expect("watch minutes");
    assert_eq!((watch.value.as_str(), watch.source), ("15", Source::Default));
    assert_eq!(setting(&settings, "role_slots[0].model").map(|slot| slot.source), Some(Source::Line(21)));
}

#[test]
fn a_missing_machine_table_shows_defaults_unless_its_presence_turns_a_feature_on() {
    // Setup
    let machine = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";

    // Execute
    let settings = effective(ConfigFile::Machine, machine).expect("settings");

    // Assert
    let start = setting(&settings, "schedule.daytime_start_hour").expect("schedule default");
    assert_eq!((start.value.as_str(), start.source), ("8", Source::Default));
    assert!(setting(&settings, "aeon.watch_minutes").is_none(), "no [aeon] means no aeon");
    assert!(setting(&settings, "agents.spec.skills").is_none(), "an empty default under a missing table says nothing");
}

#[test]
fn a_missing_manifest_table_falls_back_to_its_defaults() {
    // Execute
    let settings = effective(ConfigFile::Manifest, "default_branch = \"master\"\n").expect("settings");

    // Assert
    let branch = setting(&settings, "default_branch").expect("default branch");
    assert_eq!((branch.value.as_str(), branch.source), ("\"master\"", Source::Line(1)));
    let lines = setting(&settings, "review.max_diff_lines").expect("max diff lines");
    assert_eq!((lines.value.as_str(), lines.source), ("500", Source::Default));
}

#[test]
fn pools_resolve_harness_defaults_and_name_the_line_each_entry_comes_from() {
    // Execute
    let pools = pools(MACHINE).expect("pools");

    // Assert
    let aeon = setting(&pools, "roles.aeon[0]").expect("aeon chain");
    assert_eq!(
        (aeon.value.as_str(), aeon.source),
        ("claude/sonnet, effort low, context_limit 400000", Source::Line(18))
    );
    let implementation = setting(&pools, "roles.implementation[0]").expect("implicit pool");
    assert_eq!(implementation.value, "claude/opus, effort unset, context_limit 400000, 2 day, 3 night");
    assert_eq!(implementation.source, Source::Line(6), "an implicit entry comes from its harness table");
    let second = setting(&pools, "roles.implementation[1]").expect("second harness");
    assert_eq!(
        (second.value.as_str(), second.source),
        ("pi, effort unset, context_limit 400000, 1 day, 1 night", Source::Line(11))
    );
}

#[test]
fn a_machine_without_a_aeon_table_runs_no_aeon() {
    // Execute
    let pools = pools("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n").expect("pools");

    // Assert
    let aeon = setting(&pools, "roles.aeon").expect("aeon line");
    assert!(aeon.value.starts_with("off"), "{}", aeon.value);
}

const INLINE: &str = r#"role_slots = [
    { role = "implementation", harness = "claude", model = "opus", daytime_slots = 1, nighttime_slots = 1 },
]

[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1
"#;

#[test]
fn an_inline_role_slots_entry_names_its_line_in_the_key_walk() {
    // Execute
    let settings = effective(ConfigFile::Machine, INLINE).expect("settings");

    // Assert
    let model = setting(&settings, "role_slots[0].model").expect("inline entry model");
    assert_eq!((model.value.as_str(), model.source), ("\"opus\"", Source::Line(2)));
}

#[test]
fn an_inline_role_slots_entry_names_its_line_in_the_pool() {
    // Execute
    let pools = pools(INLINE).expect("pools");

    // Assert
    let implementation = setting(&pools, "roles.implementation[0]").expect("inline pool entry");
    assert_eq!(implementation.value, "claude/opus, effort unset, context_limit 400000, 1 day, 1 night");
    assert_eq!(implementation.source, Source::Line(2));
}
