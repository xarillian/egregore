use proptest::prelude::*;
use serde_json::Value;

use super::{Step, apply, check, parse_document};
use crate::archon_files::ArchonFiles;
use crate::error::Result;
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

/// Returns `text` with the value at `steps` set to `new`, when the result loads as `file`.
fn with_value(file: ConfigFile, text: &str, steps: &[Step], new: Option<&Value>) -> Result<String> {
    let mut document = parse_document(text)?;
    apply(&mut document, steps, new)?;
    let changed = document.to_string();
    check(file, &changed, &ArchonFiles::default())?;
    Ok(changed)
}

#[test]
fn a_changed_value_changes_its_line_and_keeps_every_comment() {
    // Setup
    let effort = [key("role_slots"), Step::Index(0), key("effort")];

    // Execute
    let changed = with_value(ConfigFile::Machine, MACHINE, &effort, Some(&Value::from("low"))).expect("changes");

    // Assert
    assert_eq!(changed, MACHINE.replace("effort = \"high\" #", "effort = \"low\" #"));
}

#[test]
fn a_value_in_a_table_the_file_lacks_adds_the_table() {
    // Execute
    let changed =
        with_value(ConfigFile::Machine, "", &[key("schedule"), key("daytime_start_hour")], Some(&Value::from(7)));

    // Assert
    assert_eq!(changed.expect("changes"), "[schedule]\ndaytime_start_hour = 7\n");
}

#[test]
fn a_value_two_tables_deep_adds_the_header_of_its_own_table_only() {
    // Setup
    let action = [key("notify"), key("herdr"), key("action")];

    // Execute
    let changed = with_value(ConfigFile::Machine, "", &action, Some(&Value::from("peek")));

    // Assert
    assert_eq!(changed.expect("changes"), "[notify.herdr]\naction = \"peek\"\n");
}

#[test]
fn a_value_in_an_inline_table_stays_inline() {
    // Execute
    let changed = with_value(
        ConfigFile::Machine,
        "schedule = { daytime_end_hour = 20 }\n",
        &[key("schedule"), key("daytime_start_hour")],
        Some(&Value::from(7)),
    );

    // Assert
    assert_eq!(changed.expect("changes"), "schedule = { daytime_end_hour = 20 , daytime_start_hour = 7 }\n");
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
fn a_value_that_would_not_load_is_refused_with_the_reason() {
    // Execute
    let refused = with_value(ConfigFile::Machine, MACHINE, &[key("poll_interval_secs")], Some(&Value::from(0)));

    // Assert
    let reason = refused.expect_err("refused").to_string();
    assert!(reason.contains("poll_interval_secs must be greater than zero"), "{reason}");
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
    let refused = nowhere.map(|steps| with_value(ConfigFile::Machine, MACHINE, steps, Some(&Value::from(1))).is_err());

    // Assert
    assert_eq!(refused, [true; 4]);
}

#[test]
fn a_manifest_is_checked_as_a_manifest() {
    // Execute
    let set = with_value(ConfigFile::Manifest, "", &[key("default_branch")], Some(&Value::from("trunk")));
    let refused = with_value(ConfigFile::Manifest, "", &[key("poll_interval_secs")], Some(&Value::from(60)));

    // Assert
    assert_eq!(set.expect("changes"), "default_branch = \"trunk\"\n");
    assert!(refused.is_err());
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
        let changed = with_value(ConfigFile::Machine, &text, &steps, Some(&Value::from(minutes)));

        // Assert
        prop_assume!(changed.is_ok());
        let changed = changed.expect("changes");
        let Some(Step::Key(name)) = steps.last() else { return Ok(()) };
        let others = |text: &str| -> Vec<String> {
            text.lines().filter(|line| !line.starts_with(name.as_str())).map(str::to_owned).collect()
        };
        prop_assert_eq!(others(&changed), others(&text));
        let mut before: toml::Value = toml::from_str(&text).expect("before");
        let mut after: toml::Value = toml::from_str(&changed).expect("after");
        prop_assert_eq!(take(&mut after, &steps), Some(toml::Value::Integer(minutes)));
        take(&mut before, &steps);
        prop_assert_eq!(before, after);
    }
}

proptest! {
    #[test]
    fn an_edited_list_holds_exactly_its_new_items_however_its_lines_and_comments_stood(
        gaps in prop::collection::vec(prop::sample::select(vec!["", " ", "\n  ", " # why\n  ", "\n  # above\n  "]), 5),
        end in prop::sample::select(vec!["", "\n", " # last\n", ",\n", ", # last\n"]),
        new in prop::sample::subsequence(vec!["a", "b", "c", "d", "new"], 0..=5).prop_shuffle(),
    ) {
        // Setup
        let items: Vec<String> = ["a", "b", "c", "d"].iter().zip(&gaps).map(|(item, gap)| format!("{gap}\"{item}\"")).collect();
        let text = format!("verify_cmd = [{}{end}]\n", items.join(","));

        // Execute
        let new = Value::from(new);
        let changed = with_value(ConfigFile::Manifest, &text, &[key("verify_cmd")], Some(&new)).expect("changes");

        // Assert
        let after: toml::Table = toml::from_str(&changed).expect("TOML");
        prop_assert_eq!(serde_json::to_value(&after["verify_cmd"]).expect("JSON"), new, "{}", changed);
    }
}

/// Returns `text` after `new` is set at `steps`, or removed without it.
fn applied(text: &str, steps: &[Step], new: Option<&Value>) -> Result<String> {
    let mut document = parse_document(text)?;
    apply(&mut document, steps, new)?;
    Ok(document.to_string())
}

#[test]
fn an_entry_is_added_after_the_last_one_and_removed_by_its_position_in_either_form_of_a_list() {
    // Setup
    let lists = ["slots = [{ n = 0 }, { n = 1 }]\n", "[[slots]]\nn = 0\n\n[[slots]]\nn = 1\n"];
    let new = serde_json::json!({ "n": 2 });
    let numbers = |text: String| -> Vec<i64> {
        let table: toml::Table = toml::from_str(&text).expect("TOML");
        table["slots"].as_array().expect("list").iter().filter_map(|slot| slot["n"].as_integer()).collect()
    };

    for list in lists {
        // Execute
        let at = |index| [key("slots"), Step::Index(index)];
        let added = applied(list, &at(2), Some(&new));
        let too_far = applied(list, &at(3), Some(&new));
        let removed = [0, 1].map(|index| applied(list, &at(index), None).expect("removes"));

        // Assert
        assert_eq!(numbers(added.expect("adds")), [0, 1, 2]);
        assert!(too_far.is_err());
        assert_eq!(removed.map(numbers), [[1], [0]]);
    }
}

#[test]
fn a_removal_of_what_is_not_there_leaves_the_file_as_it_is() {
    // Setup
    let text = "n = 1\ninline = { a = 1 }\nslots = [{ n = 0 }]\n\n[[tables]]\nn = 0\n";
    let absent: [&[Step]; 8] = [
        &[key("gone")],
        &[key("n"), key("below")],
        &[key("inline"), key("gone"), key("below")],
        &[key("slots"), Step::Index(1)],
        &[key("slots"), Step::Index(1), key("n")],
        &[key("tables"), Step::Index(1)],
        &[key("tables"), Step::Index(2), key("n")],
        &[key("n"), Step::Index(0)],
    ];

    for steps in absent {
        // Execute
        let changed = applied(text, steps, None);

        // Assert
        assert_eq!(changed.expect("nothing to do"), text, "{steps:?}");
    }
}

#[test]
fn a_list_that_loses_its_first_item_keeps_the_spacing_of_its_brackets() {
    // Setup
    let lists = [("x = [\"a\", \"b\"]\n", "x = [\"b\"]\n"), ("x = [ \"a\", \"b\" ]\n", "x = [ \"b\" ]\n")];

    for (list, expected) in lists {
        // Execute
        let changed = applied(list, &[key("x")], Some(&serde_json::json!(["b"])));

        // Assert
        assert_eq!(changed.expect("changes"), expected);
    }
}

fn take(value: &mut toml::Value, steps: &[Step]) -> Option<toml::Value> {
    match steps {
        [Step::Key(last)] => value.as_table_mut()?.remove(last),
        [Step::Key(first), rest @ ..] => take(value.get_mut(first)?, rest),
        _ => None,
    }
}

#[test]
fn an_archon_file_is_checked_against_the_keys_of_an_archon() {
    // Execute
    let [known, unknown] = ["effort = \"low\"\n", "moddel = \"opus\"\n"]
        .map(|text| check(ConfigFile::Archon, text, &ArchonFiles::default()));

    // Assert
    assert!(known.is_ok(), "{known:?}");
    assert!(unknown.expect_err("unknown key").to_string().contains("moddel"));
}
