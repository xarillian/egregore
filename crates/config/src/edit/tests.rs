use std::fs;
use std::path::PathBuf;

use proptest::prelude::*;
use toml_edit::Value;

use super::{Step, set_value, with_value};
use crate::migration::ConfigFile;

const MACHINE: &str = "\
# How often the daemon polls.
poll_interval_secs = 300 # seconds

[aeon]
watch_minutes = 15

[harnesses.claude]
daytime_slots = 1
nighttime_slots = 2
stall_minutes = 20

# Implementation runs first on Claude.
[[role_slots]]
role = \"implementation\"
harness = \"claude\"
model = \"claude-opus-5-6\"
daytime_slots = 1
nighttime_slots = 1
effort = \"high\" # raise for hard weeks
";

fn key(name: &str) -> Step {
    Step::Key(name.to_owned())
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("egregore-edit-{name}-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).expect("scratch directory");
    dir
}

#[test]
fn a_changed_value_changes_its_line_and_keeps_every_comment() {
    // Setup
    let effort = [key("role_slots"), Step::Index(0), key("effort")];

    // Execute
    let changed = with_value(ConfigFile::Machine, MACHINE, &effort, Some(Value::from("low"))).expect("changes");

    // Assert
    assert_eq!(changed, MACHINE.replace("effort = \"high\" #", "effort = \"low\" #"));
}

#[test]
fn a_value_in_a_table_the_file_lacks_adds_the_table() {
    // Execute
    let changed = with_value(ConfigFile::Machine, "", &[key("digest"), key("hour")], Some(Value::from(7)));

    // Assert
    assert_eq!(changed.expect("changes"), "[digest]\nhour = 7\n");
}

#[test]
fn a_value_two_tables_deep_adds_the_header_of_its_own_table_only() {
    // Setup
    let action = [key("notify"), key("herdr"), key("action")];

    // Execute
    let changed = with_value(ConfigFile::Machine, "", &action, Some(Value::from("peek")));

    // Assert
    assert_eq!(changed.expect("changes"), "[notify.herdr]\naction = \"peek\"\n");
}

#[test]
fn a_file_that_is_missing_is_created_and_one_that_cannot_be_read_is_left_alone() {
    // Setup
    let dir = scratch("unreadable");
    let (missing, binary) = (dir.join("missing.toml"), dir.join("binary.toml"));
    fs::write(&binary, [0xff, 0xfe]).expect("file that is not text");
    let set = |path| set_value(ConfigFile::Machine, path, &[key("poll_interval_secs")], Some(Value::from(60)));

    // Execute
    let created = set(&missing);
    let refused = set(&binary);

    // Assert
    created.expect("creates the file");
    assert_eq!(fs::read_to_string(&missing).expect("read"), "poll_interval_secs = 60\n");
    refused.expect_err("the file is not text");
    assert_eq!(fs::read(&binary).expect("read"), [0xff, 0xfe]);
}

#[test]
fn a_value_in_an_inline_table_stays_inline() {
    // Execute
    let changed = with_value(
        ConfigFile::Machine,
        "digest = { enabled = true }\n",
        &[key("digest"), key("hour")],
        Some(Value::from(7)),
    );

    // Assert
    assert_eq!(changed.expect("changes"), "digest = { enabled = true , hour = 7 }\n");
}

#[test]
fn a_removed_value_leaves_the_rest_of_its_table() {
    // Execute
    let changed =
        with_value(ConfigFile::Machine, MACHINE, &[key("harnesses"), key("claude"), key("stall_minutes")], None);

    // Assert
    assert_eq!(changed.expect("changes"), MACHINE.replace("stall_minutes = 20\n", ""));
}

#[test]
fn a_value_that_would_not_load_is_refused_and_the_file_stays_as_it_was() {
    // Setup
    let path = scratch("refused").join("config.toml");
    fs::write(&path, MACHINE).expect("config");

    // Execute
    let refused = set_value(ConfigFile::Machine, &path, &[key("poll_interval_secs")], Some(Value::from(0)));

    // Assert
    let reason = refused.expect_err("refused").to_string();
    assert!(reason.contains("poll_interval_secs must be greater than zero"), "{reason}");
    assert_eq!(fs::read_to_string(&path).expect("config"), MACHINE);
}

#[test]
fn steps_that_lead_nowhere_are_refused() {
    // Setup
    let nowhere: [&[Step]; 4] = [
        &[],
        &[key("role_slots"), Step::Index(0)],
        &[key("role_slots"), Step::Index(9), key("effort")],
        &[key("poll_interval_secs"), key("effort")],
    ];

    // Execute
    let refused = nowhere.map(|steps| with_value(ConfigFile::Machine, MACHINE, steps, Some(Value::from(1))).is_err());

    // Assert
    assert_eq!(refused, [true; 4]);
}

#[test]
fn a_manifest_is_checked_as_a_manifest() {
    // Execute
    let set = with_value(ConfigFile::Manifest, "", &[key("default_branch")], Some(Value::from("trunk")));
    let refused = with_value(ConfigFile::Manifest, "", &[key("poll_interval_secs")], Some(Value::from(60)));

    // Assert
    assert_eq!(set.expect("changes"), "default_branch = \"trunk\"\n");
    assert!(refused.is_err());
}

#[test]
fn a_symlinked_config_stays_a_symlink_to_the_changed_file() {
    // Setup
    let dir = scratch("symlink");
    let (link, target) = (dir.join("config.toml"), dir.join("dotfiles.toml"));
    fs::write(&target, MACHINE).expect("target");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");

    // Execute
    set_value(ConfigFile::Machine, &link, &[key("poll_interval_secs")], Some(Value::from(60))).expect("sets");

    // Assert
    assert_eq!(fs::read_link(&link).expect("still a symlink"), target);
    assert!(fs::read_to_string(&target).expect("target").contains("poll_interval_secs = 60 # seconds"));
}

proptest! {
    #[test]
    fn a_write_changes_only_the_key_it_names(
        minutes in 1_i64..100_000,
        slots in 0_i64..64,
        steps in prop::sample::select(vec![
            vec![key("poll_interval_secs")],
            vec![key("default_cooldown_minutes")],
            vec![key("aeon"), key("watch_minutes")],
            vec![key("harnesses"), key("claude"), key("stall_minutes")],
        ]),
    ) {
        // Setup
        let text = MACHINE.replace("nighttime_slots = 2", &format!("nighttime_slots = {slots}"));

        // Execute
        let changed = with_value(ConfigFile::Machine, &text, &steps, Some(Value::from(minutes)));

        // Assert
        prop_assume!(changed.is_ok());
        let mut before: toml::Value = toml::from_str(&text).expect("before");
        let mut after: toml::Value = toml::from_str(&changed.expect("changes")).expect("after");
        prop_assert_eq!(take(&mut after, &steps), Some(toml::Value::Integer(minutes)));
        take(&mut before, &steps);
        prop_assert_eq!(before, after);
    }
}

fn take(value: &mut toml::Value, steps: &[Step]) -> Option<toml::Value> {
    match steps {
        [Step::Key(last)] => value.as_table_mut()?.remove(last),
        [Step::Key(first), rest @ ..] => take(value.get_mut(first)?, rest),
        _ => None,
    }
}
