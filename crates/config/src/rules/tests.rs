use std::fs;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use serde_json::{Value, json};

use super::{Lint, ReviewClassifier, RuleKind, RuleText, mapping, with_rule_value};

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
thresholds: [{at_least: 0.7, result: pass}, {at_least: 0, result: ask}] # benched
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
        prop::collection::vec(any::<char>(), 0..12).prop_map(String::from_iter),
        prop::collection::vec(
            prop::sample::select(vec![
                'a', '\u{0}', '\u{7}', '\u{7f}', '\u{85}', '\u{2028}', '\u{2029}', '\u{feff}', '\u{fffe}', '\u{ffff}',
                '\r', '\t'
            ]),
            1..6
        )
        .prop_map(String::from_iter),
        prop::sample::select(vec!["yes", "null", "1.5", "", " ", "- a", "a: b", "#c", "{", "\n", "a\n"])
            .prop_map(str::to_owned),
    ]
}

fn any_edit() -> impl Strategy<Value = (Vec<String>, Value)> {
    prop_oneof![
        any_text().prop_map(|text| (key(&["instructions"]), json!(text))),
        (prop::sample::select(vec!["yes", "no", "clean", "empty", "new", "on"]), any_text())
            .prop_map(|(answer, text)| (key(&["criteria", answer]), json!(text))),
        (any_text(), any_text()).prop_map(|(answer, text)| (key(&["criteria", &answer]), json!(text))),
        prop::collection::vec(any_text(), 0..4).prop_map(|files| (key(&["files"]), json!(files))),
        any::<bool>().prop_map(|enabled| (key(&["enabled"]), json!(enabled))),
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

/// Names and texts whose quotes, escapes, colons, and `#` a careless reader takes for the end of the text.
fn any_awkward_text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop::sample::select(vec!["a", "yes", ": ", ":", " # ", "#", "\"", "'", "\\", " ", "é", "[", ","]),
        1..6,
    )
    .prop_map(|parts| parts.concat())
}

const QUOTES: [fn(&str) -> String; 2] =
    [|text| json!(text).to_string(), |text| format!("'{}'", text.replace('\'', "''"))];

proptest! {
    #[test]
    fn an_edited_answer_keeps_its_comment_and_every_other_line_whatever_the_quotes_hold(
        answers in prop::collection::btree_map(any_awkward_text(), (any_awkward_text(), prop::sample::select(QUOTES.to_vec()), prop::sample::select(QUOTES.to_vec())), 1..5),
        chosen in any::<prop::sample::Index>(),
        new in prop::option::of("[a-z]{1,8}"),
    ) {
        // `validate_classifier` refuses a rule without answers.
        prop_assume!(new.is_some() || answers.len() > 1);

        // Setup
        let mut lines = vec!["instructions: Is it?".to_owned(), "criteria:".to_owned()];
        for (index, (name, (text, quote_name, quote_text))) in answers.iter().enumerate() {
            lines.push(format!("  # above {index}"));
            lines.push(format!("  {}: {} # after {index}", quote_name(name), quote_text(text)));
        }
        lines.push("merges_on: [a] # end".to_owned());
        let chosen = chosen.index(answers.len());
        let at = 3 + 2 * chosen;
        let name = answers.keys().nth(chosen).expect("answer");

        // Execute
        let edit = new.as_ref().map(|new| json!(new));
        let changed = with_rule_value(&(lines.join("\n") + "\n"), &key(&["criteria", name]), edit.as_ref()).expect("changes");

        // Assert
        let changed: Vec<&str> = changed.lines().collect();
        prop_assert_eq!(&changed[..at], &lines[..at]);
        let below = lines.len() - at - 1;
        prop_assert_eq!(&changed[changed.len() - below..], &lines[at + 1..]);
        let edited = &changed[at..changed.len() - below];
        let comment = format!(" # after {chosen}");
        match new {
            Some(_) => prop_assert!(edited[0].ends_with(&comment), "{:?}", edited),
            None => prop_assert!(edited.is_empty(), "{:?}", edited),
        }
    }

    #[test]
    fn a_changed_list_keeps_the_comments_of_the_items_that_stay_or_change_in_place_and_those_below_the_last_item(
        items in prop::collection::btree_set(any_awkward_text(), 1..5),
        kept in prop::collection::vec(any::<bool>(), 5),
        added in 0_usize..3,
        below in prop::option::of(Just("  # below".to_owned())),
    ) {
        // Setup
        let items: Vec<String> = items.into_iter().collect();
        let with_comments = |of: &String, written: &str| {
            vec![format!("  # above {of:?}"), format!("  - {written} # after {of:?}")]
        };
        let unchanged = |item: &String| with_comments(item, &QUOTES[0](item));
        let list = |lines: Vec<String>| [vec!["files:".to_owned()], lines].concat().join("\n") + "\n";
        let text = list(items.iter().flat_map(unchanged).chain(below.clone()).collect());
        let stay: Vec<&String> = items.iter().zip(&kept).filter_map(|(item, stays)| stays.then_some(item)).collect();
        let new: Vec<String> = stay.iter().copied().cloned().chain((0..added).map(|n| format!("new/{n}"))).collect();
        // `rewritten` drops the comments of a list that it empties.
        prop_assume!(!new.is_empty());

        // Execute
        let changed = with_rule_value(&text, &key(&["files"]), Some(&json!(new))).expect("changes");

        // Assert
        let added = (stay.len()..new.len()).flat_map(|index| {
            let replaced = items.get(index).filter(|_| new.len() == items.len() && !kept[index]);
            replaced.map_or_else(|| vec![format!("  - {}", new[index])], |old| with_comments(old, &new[index]))
        });
        let expected = stay.iter().copied().flat_map(unchanged).chain(added).chain(below);
        prop_assert_eq!(changed, list(expected.collect()));
    }

    #[test]
    fn a_long_text_fills_its_lines_and_breaks_no_wider_gap(
        words in prop::collection::vec(("[a-z]{1,14}", 1_usize..3), 1..80),
    ) {
        // Setup
        let text: String = words.iter().map(|(word, gap)| format!("{word}{}", " ".repeat(*gap))).collect();
        let text = text.trim_end();

        // Execute
        let changed = with_rule_value("", &key(&["instructions"]), Some(&json!(text))).expect("changes");

        // Assert
        prop_assert!(changed.starts_with("instructions: >-\n"), "{}", changed);
        let lines: Vec<&str> = changed.lines().skip(1).collect();
        for pair in lines.windows(2) {
            let next = pair[1].trim_start().split(' ').next().expect("word");
            prop_assert!(pair[0].len() + 1 + next.len() > 110, "{} could hold {next}", pair[0]);
        }
        for line in lines.iter().filter(|line| line.len() > 110) {
            let mut last_break = line.trim_start().match_indices(' ').filter(|(at, _)| {
                let (before, after) = line.trim_start().split_at(*at);
                !before.ends_with(' ') && !after.starts_with("  ")
            });
            prop_assert!(last_break.next_back().is_none_or(|(at, _)| at + 2 <= 110), "{line} breaks too late");
        }
    }
}

#[test]
fn a_new_table_goes_below_keys_that_are_not_indented() {
    // Execute
    let changed = changed("instructions: Is it?\n", &["criteria", "a"], &json!("It is."));

    // Assert
    assert_eq!(changed, "instructions: Is it?\ncriteria:\n  a: >-\n    It is.\n");
}

#[test]
fn a_value_over_several_lines_is_replaced_unless_a_comment_inside_it_would_go() {
    // Setup
    let files = |inside: &str| format!("files: [\n  a,{inside}\n  b\n]\n");
    let block = "instructions: |-\n  Is it?\n  See # 4 there.\n";

    // Execute
    let plain = with_rule_value(&files(""), &key(&["files"]), Some(&json!(["c"])));
    let commented = with_rule_value(&files(" # why"), &key(&["files"]), Some(&json!(["c"])));
    let text = with_rule_value(block, &key(&["instructions"]), Some(&json!("Is it?")));

    // Assert
    assert_eq!(plain.expect("changes"), "files: [c]\n");
    assert!(commented.is_err());
    assert_eq!(text.expect("changes"), "instructions: >-\n  Is it?\n");
}

#[test]
fn an_item_over_several_lines_is_replaced_unless_a_comment_inside_it_would_go() {
    // Setup
    let thresholds = |inside: &str| {
        format!("thresholds:\n  - at_least: 0.9\n    result: pass{inside}\n  - {{at_least: 0, result: hold}} # rest\n")
    };
    let lower = json!([{"at_least": 0.85, "result": "pass"}, {"at_least": 0, "result": "hold"}]);

    // Execute
    let plain = with_rule_value(&thresholds(""), &key(&["thresholds"]), Some(&lower));
    let commented = with_rule_value(&thresholds(" # agreed in May"), &key(&["thresholds"]), Some(&lower));

    // Assert
    assert_eq!(
        plain.expect("changes"),
        "thresholds:\n  - {at_least: 0.85, result: pass}\n  - {at_least: 0, result: hold} # rest\n"
    );
    assert!(commented.is_err());
}

#[test]
fn an_item_of_block_text_with_number_signs_is_replaced_whole_and_the_comment_below_it_stays() {
    // Setup
    let text = "files:\n  - >-\n    docs/note #3\n    # 4.md\n  # why b\n  - b\n";

    // Execute
    let changed = changed(text, &["files"], &json!(["docs/note.md", "b"]));

    // Assert
    assert_eq!(changed, "files:\n  - docs/note.md\n  # why b\n  - b\n");
}

#[test]
fn a_dash_inside_an_item_starts_no_item() {
    // Setup
    let text = "files:\n  - >- # odd\n    -x.rs\n  - b\n";

    // Execute
    let changed = changed(text, &["files"], &json!(["-x.rs", "b", "c"]));

    // Assert
    assert_eq!(changed, format!("{text}  - c\n"));
}

#[test]
fn a_comment_after_quotes_in_a_list_stays() {
    // Execute
    let changed = changed("files: [\"a # b\", 'it''s # c'] # why\n", &["files"], &json!(["d"]));

    // Assert
    assert_eq!(changed, "files: [d] # why\n");
}

#[test]
fn a_rule_without_a_passing_answer_among_its_criteria_does_not_load() {
    // Setup
    let text = "instructions: Is it?\ncriteria: {a: one}\nmerges_on: [b]\n";

    // Execute
    let refused = [ReviewClassifier::parse("r", text).map(drop), Lint::parse("r", text).map(drop)];

    // Assert
    for refused in refused {
        assert!(refused.expect_err("refuses").to_string().contains("lists `b` in `merges_on`"));
    }
}

#[test]
fn a_rule_of_any_kind_that_sets_min_probability_is_refused_with_the_thresholds_to_write() {
    // Setup
    let text = |kind: RuleKind| {
        format!("instructions: Is it?\ncriteria: {{a: one}}\n{}: [a]\nmin_probability: 0.7\n", kind.passing_key())
    };

    // Execute
    let refused = RuleKind::ALL.map(|kind| kind.check("scope", &text(kind)).expect_err("removed key").to_string());

    // Assert
    for (message, below) in refused.iter().zip(["fail", "hold", "fail"]) {
        assert!(message.contains("`scope` sets min_probability"), "{message}");
        assert!(message.contains(&format!(r#"{{"at_least":0.0,"result":"{below}"}}]"#)), "{message}");
    }
}

#[test]
fn a_lint_judges_the_files_that_it_names_or_every_file_and_runs_unless_it_is_turned_off() {
    // Setup
    let lint = |keys: &str| {
        Lint::parse("l", &format!("instructions: Is it?\ncriteria: {{a: one}}\nmerges_on: [a]\n{keys}")).expect("loads")
    };
    let judged = |lint: &Lint| ["a.rs", "b.md"].map(|path| lint.judges(Path::new(path)));

    // Execute
    let (every, named, off) = (lint(""), lint("files: [\"*.rs\"]\n"), lint("enabled: false\n"));

    // Assert
    assert_eq!([judged(&every), judged(&named)], [[true, true], [true, false]]);
    assert_eq!([every.is_enabled(), off.is_enabled()], [true, false]);
}
