use std::collections::BTreeMap;

use proptest::prelude::*;

use super::{ChangedLine, LineKind, Tables, changed_lines};

fn shown(lines: &[ChangedLine]) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            let mark = match line.kind {
                LineKind::Table => ' ',
                LineKind::Added => '+',
                LineKind::Removed => '-',
            };
            format!("{mark}{}", line.text)
        })
        .collect()
}

#[test]
fn a_changed_line_stands_below_the_header_of_its_table() {
    // Setup
    let before = "a = 1\n\n[review] # triage\nmax = 1\nruns = \"ci\"\n\n[ci]\nn = 2\n";
    let after = "a = 1\n\n[review] # triage\nmax = 5\nruns = \"ci\"\n\n[ci]\nn = 3\n";

    // Execute
    let lines = changed_lines(before, after, Tables::Toml);

    // Assert
    assert_eq!(shown(&lines), [" [review]", "-max = 1", "+max = 5", " [ci]", "-n = 2", "+n = 3"]);
}

#[test]
fn a_new_table_shows_its_header_once() {
    // Execute
    let lines = changed_lines("a = 1\n", "a = 1\n\n[review]\nmax = 5\n", Tables::Toml);

    // Assert
    assert_eq!(shown(&lines), ["+", "+[review]", "+max = 5"]);
}

#[test]
fn a_line_that_starts_with_a_bracket_is_no_table_outside_toml() {
    // Execute
    let lines = changed_lines("[a]\none\n", "[a]\ntwo\n", Tables::None);

    // Assert
    assert_eq!(shown(&lines), ["-one", "+two"]);
}

fn lines_of(text: &str) -> BTreeMap<&str, i64> {
    text.lines().fold(BTreeMap::new(), |mut counts, line| {
        *counts.entry(line).or_insert(0) += 1;
        counts
    })
}

/// Returns how many lines the longest common subsequence of two texts has, one row at a time.
fn most_lines_in_common(before: &[&str], after: &[&str]) -> usize {
    let mut row = vec![0; after.len() + 1];
    for old in before {
        let above = row.clone();
        for (column, new) in after.iter().enumerate() {
            row[column + 1] = if old == new { above[column] + 1 } else { above[column + 1].max(row[column]) };
        }
    }
    row[after.len()]
}

#[test]
fn a_change_in_a_list_of_tables_is_named_by_the_first_key_of_its_entry() {
    // Setup
    let before = "[[slots]]\nrole = \"spec\"\nn = 1\n\n[[slots]]\nrole = \"aeon\"\nn = 1\n\n[[slots]]\n# none\nn = 1\n";
    let second = before.replace("\"aeon\"\nn = 1", "\"aeon\"\nn = 2");
    let first_key = before.replace("\"aeon\"", "\"spec\"");
    let without_key = before.replace("# none\nn = 1", "# none\nn = 2");

    // Execute
    let lines = [second, first_key, without_key].map(|after| shown(&changed_lines(before, &after, Tables::Toml)));

    // Assert
    assert_eq!(lines[0], [" [[slots]] role = \"aeon\"", "-n = 1", "+n = 2"]);
    assert_eq!(lines[1], [" [[slots]]", "-role = \"aeon\"", "+role = \"spec\""]);
    assert_eq!(lines[2], [" [[slots]]", "-n = 1", "+n = 2"]);
}

proptest! {
    #[test]
    fn the_changed_lines_turn_the_lines_of_one_text_into_those_of_the_other(
        before in "([abc]?\n){0,12}",
        after in "([abc]?\n){0,12}",
    ) {
        // Setup
        let mut counts = lines_of(&before);

        // Execute
        let lines = changed_lines(&before, &after, Tables::None);

        // Assert
        for line in &lines {
            let change = if line.kind == LineKind::Added { 1 } else { -1 };
            *counts.entry(&line.text).or_insert(0) += change;
        }
        counts.retain(|_, count| *count != 0);
        prop_assert_eq!(counts, lines_of(&after));
        let removed = lines.iter().filter(|line| line.kind == LineKind::Removed).count();
        let (before, after): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
        prop_assert_eq!(before.len() - removed, most_lines_in_common(&before, &after), "{:?}", shown(&lines));
    }
}
