use std::collections::BTreeSet;

use fluent_syntax::parser;
use proptest::prelude::*;

use super::{MEANINGS, OwnPlaceholders, SHIPPED, meaning_in, of_prompts, with_placeholder};
use crate::templates::TEMPLATES;

fn reason(ftl: &str) -> String {
    OwnPlaceholders::parse(ftl).expect_err("refusal").to_string()
}

#[test]
fn the_shipped_descriptions_are_valid_fluent_and_read_as_written() {
    // Execute
    let parsed = parser::parse(SHIPPED);

    // Assert
    assert!(parsed.is_ok(), "{parsed:?}");
    for (name, described) in MEANINGS.iter() {
        let reads_as_written = |text: &String| !text.is_empty() && SHIPPED.contains(text.as_str());
        assert!(!described.is_empty() && described.values().all(reads_as_written), "{name}: {described:?}");
    }
}

#[test]
fn every_placeholder_of_a_template_is_described_and_no_description_is_left_over() {
    // Setup
    let filled_in: BTreeSet<(&str, &str)> = TEMPLATES
        .iter()
        .flat_map(|template| template.placeholders().iter().map(|name| (template.name(), *name)))
        .collect();

    // Execute
    let described: BTreeSet<(&str, &str)> = MEANINGS
        .keys()
        .flat_map(|name| TEMPLATES.iter().map(move |template| (template.name(), *name)))
        .filter(|(template, name)| meaning_in(template, name).is_some())
        .collect();

    // Assert
    assert_eq!(described, filled_in);
    assert!(of_prompts().contains_key("agent_marker"));
}

#[test]
fn a_persons_placeholder_goes_into_a_template_and_the_others_stay() {
    // Setup
    let own = OwnPlaceholders::parse("# Who to ask\nteam = Platform\nowner = { team } desk\n").expect("placeholders");

    // Execute
    let filled = own.fill("{{team}}, {{owner}}, {{model}}");

    // Assert
    assert_eq!(filled, "Platform, Platform desk, {{model}}");
}

#[test]
fn the_nearer_text_of_a_placeholder_wins() {
    // Setup
    let parse = |ftl| OwnPlaceholders::parse(ftl).expect("placeholders");

    // Execute
    let both = parse("team = Machine\nsite = Here\n").under(parse("team = Project\n"));

    // Assert
    assert_eq!(both.iter().collect::<Vec<_>>(), [("site", "Here"), ("team", "Project")]);
}

#[test]
fn a_file_that_cannot_give_each_placeholder_a_text_is_refused_with_the_reason() {
    for (ftl, expected) in [
        ("team = Platform\nnot fluent\n", "line 2"),
        ("model = opus\n", "egregore fills in `{{model}}` itself"),
        ("team =\n    .meaning = Ours\n", "has no text"),
        ("team = { missing }\n", "cannot be worked out"),
        ("team = { team }\n", "cannot be worked out"),
        ("team = One\nteam = Two\n", "two entries"),
        ("team = {\"{{model}}\"}\n", "inside another"),
    ] {
        // Execute
        let refusal = reason(ftl);

        // Assert
        assert!(refusal.contains(expected), "{ftl}: {refusal}");
    }
}

#[test]
fn an_edit_keeps_the_comments_and_the_other_placeholders() {
    // Setup
    let ftl = "### Ours\n\n# Who to ask\nteam = Platform\nsite = Here\n";

    // Execute
    let changed = with_placeholder(ftl, "team", Some("Core")).expect("change");
    let removed = with_placeholder(&changed, "site", None).expect("removal");

    // Assert
    assert_eq!(changed, "### Ours\n\n# Who to ask\nteam = Core\nsite = Here\n");
    assert_eq!(removed, "### Ours\n\n# Who to ask\nteam = Core\n");
}

#[test]
fn a_name_that_egregore_fills_in_or_fluent_cannot_hold_is_refused() {
    for name in ["model", "", "two words", "1st", "-team", "té"] {
        // Execute
        let added = with_placeholder("", name, Some("text"));

        // Assert
        assert!(added.is_err(), "{name}");
    }
}

proptest! {
    #[test]
    fn a_placeholder_gives_back_every_text_that_was_written_to_it(
        text in "([a-z{}\\[\\]*.#=\"\\\\é -]{0,8}\n){0,4}[a-z{}\\[\\]*.#=\"\\\\é -]{0,8}",
    ) {
        // Setup
        prop_assume!(!text.contains("{{"));

        // Execute
        let ftl = with_placeholder("first = 1\n", "team", Some(&text)).expect("change");
        let own = OwnPlaceholders::parse(&ftl).expect("placeholders");

        // Assert
        prop_assert_eq!(own.iter().collect::<Vec<_>>(), [("first", "1"), ("team", text.trim())], "{}", ftl);
    }
}
