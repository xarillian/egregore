use std::fs;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use serde_json::{Value, json};

use super::{Lint, RuleKind, RuleText, mapping, with_rule_value};

const ISSUE: &str = "\
# Holds issues that nobody can finish.
instructions: >-
  Does the issue name a result
  that a reader can check?
# Quoted, since YAML reads a bare yes as true.
criteria:
  \"yes\": >-
    It names one.

  # The common miss.
  \"no\": It names none. # short
starts_on: [\"yes\"]
min_probability: 0.7 # benched
";

const LINT: &str = "\
instructions: Is a comment empty?
criteria:
  clean: No.
  empty: Yes.
merges_on: [clean]
files:
  # Sources only.
  - \"*.rs\" # Rust
  - \"*.js\"
# Benched on past pull requests.
thresholds:
  - {at_least: 0.6, result: pass}
  - {at_least: 0, result: fail}
";

fn key(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn changed(text: &str, names: &[&str], value: &Value) -> String {
    with_rule_value(text, &key(names), Some(value)).expect("changes")
}

/// Returns the lines of `text` that hold only a comment. A `#` elsewhere can be part of a text.
fn comments(text: &str) -> Vec<&str> {
    text.lines().filter(|line| line.trim_start().starts_with('#')).collect()
}

#[test]
fn a_new_question_replaces_its_lines_and_keeps_every_other_line() {
    // Setup
    let expected = ISSUE.replace(
        "  Does the issue name a result\n  that a reader can check?\n",
        "  Does the issue say what is done when it is finished, in words that a reader who never saw the project can check\n  alone?\n",
    );

    // Execute
    let question = "Does the issue say what is done when it is finished, in words that a reader who never saw the \
                    project can check alone?";
    let changed = changed(ISSUE, &["instructions"], &json!(question));

    // Assert
    assert_eq!(comments(&changed), comments(ISSUE));
    assert_eq!(RuleText::parse(RuleKind::Issues, "scope", &changed).expect("parses").question, question);
    assert_eq!(changed.lines().skip(4).collect::<Vec<_>>(), expected.lines().skip(4).collect::<Vec<_>>());
    assert!(changed.lines().all(|line| line.chars().count() <= 110), "{changed}");
}

#[test]
fn a_changed_answer_keeps_the_comments_around_it() {
    // Execute
    let changed = changed(ISSUE, &["criteria", "no"], &json!("Nothing in it can be checked."));

    // Assert
    let expected =
        ISSUE.replace("\"no\": It names none. # short", "\"no\": >- # short\n    Nothing in it can be checked.");
    assert_eq!(changed, expected);
}

#[test]
fn a_removed_key_leaves_the_comment_above_the_next_key() {
    // Execute
    let changed = with_rule_value(LINT, &key(&["files"]), None).expect("removes");

    // Assert
    assert_eq!(changed, LINT.replace("files:\n  # Sources only.\n  - \"*.rs\" # Rust\n  - \"*.js\"\n", ""));
}

#[test]
fn an_added_list_item_keeps_the_comments_of_the_items_before_it() {
    // Execute
    let changed = changed(LINT, &["files"], &json!(["*.rs", "*.js", "docs/"]));

    // Assert
    assert_eq!(changed, LINT.replace("  - \"*.js\"\n", "  - \"*.js\"\n  - docs/\n"));
}

#[test]
fn a_changed_threshold_changes_its_line() {
    // Setup
    let thresholds = json!([{"at_least": 0.8, "result": "pass"}, {"at_least": 0, "result": "fail"}]);

    // Execute
    let changed = changed(LINT, &["thresholds"], &thresholds);

    // Assert
    assert_eq!(changed, LINT.replace("{at_least: 0.6,", "{at_least: 0.8,"));
    Lint::parse("empty", &changed).expect("still a lint");
}

#[test]
fn a_new_file_takes_its_keys_one_at_a_time_and_quotes_the_answers_that_yaml_reads_as_booleans() {
    // Setup
    let steps = [
        (key(&["instructions"]), json!("Is it ready?")),
        (key(&["criteria", "yes"]), json!("It is.")),
        (key(&["criteria", "no"]), json!("It is not.")),
        (key(&["starts_on"]), json!(["yes"])),
    ];

    // Execute
    let text = steps.iter().try_fold(String::new(), |text, (key, value)| with_rule_value(&text, key, Some(value)));

    // Assert
    let expected = "instructions: >-\n  Is it ready?\ncriteria:\n  \"yes\": >-\n    It is.\n  \"no\": >-\n    It is \
                    not.\nstarts_on: [\"yes\"]\n";
    assert_eq!(text.expect("writes"), expected);
    RuleKind::Issues.check("ready", expected).expect("loads");
}

#[test]
fn a_file_with_its_answers_on_one_line_is_refused_and_not_rewritten() {
    // Setup
    let flow = "instructions: Is it?\ncriteria: {a: one, b: two} # both\nmerges_on: [a]\n";

    // Execute
    let refused = with_rule_value(flow, &key(&["criteria", "a"]), Some(&json!("three")));

    // Assert
    let message = refused.expect_err("refuses").to_string();
    assert!(message.contains("cannot change `criteria.a`"), "{message}");
}

#[test]
fn a_text_with_line_breaks_keeps_them() {
    // Execute
    let changed = changed(ISSUE, &["instructions"], &json!("One line.\n\n  An indented one."));

    // Assert
    assert!(changed.contains("instructions: |-\n  One line.\n\n    An indented one.\n"), "{changed}");
}

#[test]
fn a_rule_lists_its_answers_in_the_order_of_the_file() {
    // Execute
    let rule = RuleText::parse(RuleKind::Lints, "empty", LINT).expect("parses");

    // Assert
    let answers: Vec<_> = rule.answers.iter().map(|answer| (answer.name.as_str(), answer.passes)).collect();
    assert_eq!(answers, [("clean", true), ("empty", false)]);
    assert_eq!(rule.options.get("files"), Some(&json!(["*.rs", "*.js"])));
}

/// Returns each rule file of this repository.
fn rules_of_this_repository() -> Vec<(RuleKind, PathBuf)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    RuleKind::ALL
        .into_iter()
        .flat_map(|kind| {
            let files = fs::read_dir(root.join(kind.dir())).expect("rule directory");
            files.map(move |file| (kind, file.expect("file").path()))
        })
        .collect()
}

#[test]
fn every_rule_of_this_repository_keeps_its_comments_when_any_of_its_keys_changes() {
    for (kind, path) in rules_of_this_repository() {
        // Setup
        let text = fs::read_to_string(&path).expect("rule");
        let rule = RuleText::parse(kind, "rule", &text).expect("parses");
        let mut edits = vec![(key(&["instructions"]), json!("Is it changed?"))];
        edits.extend(rule.answers.iter().map(|answer| (key(&["criteria", &answer.name]), json!("Changed."))));
        edits.extend(rule.answers.iter().take(1).map(|answer| (key(&[kind.passing_key()]), json!([answer.name]))));

        for (key, value) in edits {
            // Execute
            let changed = with_rule_value(&text, &key, Some(&value)).expect("changes");

            // Assert
            assert_eq!(comments(&changed), comments(&text), "{}: {}", path.display(), key.join("."));
            kind.check("rule", &changed).expect("loads");
        }
    }
}

fn any_text() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-zA-Z][a-zA-Z ,.?`'\":#-]{0,240}",
        "[ -~\n]{0,80}",
        "\\PC{0,40}",
        prop::sample::select(vec!["yes", "null", "1.5", "", " ", "- a", "a: b", "#c", "{", "\n", "a\n"])
            .prop_map(str::to_owned),
    ]
}

fn any_edit() -> impl Strategy<Value = (Vec<String>, Value)> {
    prop_oneof![
        any_text().prop_map(|text| (key(&["instructions"]), json!(text))),
        (prop::sample::select(vec!["yes", "no", "clean", "empty", "new", "on"]), any_text())
            .prop_map(|(answer, text)| (key(&["criteria", answer]), json!(text))),
        prop::collection::vec(any_text(), 0..4).prop_map(|files| (key(&["files"]), json!(files))),
        any::<bool>().prop_map(|enabled| (key(&["enabled"]), json!(enabled))),
        (0_u32..=100).prop_map(|floor| (key(&["min_probability"]), json!(f64::from(floor) / 100.0))),
        prop::collection::vec(0_u32..=100, 0..4).prop_map(|steps| {
            let steps: Vec<Value> =
                steps.iter().map(|step| json!({"at_least": f64::from(*step) / 100.0, "result": "hold"})).collect();
            (key(&["thresholds"]), json!(steps))
        }),
    ]
}

proptest! {
    #[test]
    fn an_edit_reads_back_as_its_value_and_leaves_every_other_key(
        text in prop::sample::select(vec![ISSUE, LINT]),
        (key, value) in any_edit(),
    ) {
        // Setup
        let mut expected = mapping(text).expect("yaml");
        let written = super::edit::yaml_value(&value);
        match key.as_slice() {
            [name] => drop(expected.insert(name.as_str().into(), written)),
            [table, name] => {
                let table = expected.get_mut(table.as_str()).and_then(serde_yaml_ng::Value::as_mapping_mut);
                table.expect("table").insert(name.as_str().into(), written);
            }
            _ => prop_assert!(false, "a rule key has one or two names"),
        }

        // Execute
        let changed = with_rule_value(text, &key, Some(&value));

        // Assert
        prop_assert_eq!(mapping(&changed.expect("changes")).expect("still yaml"), expected);
    }
}
