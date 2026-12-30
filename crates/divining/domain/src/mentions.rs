//! `@name` mentions in the text of a reply.

use std::collections::BTreeSet;

/// Returns the names `text` mentions as `@name`. A name is ASCII letters, digits, `-`, and `_`. An `@` that follows a
/// name character, as in an email address, mentions no one.
#[must_use]
pub fn mentions(text: &str) -> BTreeSet<String> {
    let around_signs = text.split('@').zip(text.split('@').skip(1));
    around_signs
        .filter(|(before, _)| !before.ends_with(is_name_char))
        .filter_map(|(_, after)| after.split(|ch| !is_name_char(ch)).next())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

const fn is_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::mentions;

    #[test]
    fn mentions_are_names_after_an_at_sign_but_not_email_addresses() {
        // Setup
        let text = "@aeon, can 421-ldthmrgp ask @xarillian? Mail ops@example.com. @ alone, @@issue-5: done";

        // Execute
        let named = mentions(text);

        // Assert
        assert_eq!(named.into_iter().collect::<Vec<_>>(), ["aeon", "issue-5", "xarillian"]);
    }

    proptest! {
        #[test]
        fn a_name_between_boundaries_is_found_and_one_after_a_name_character_is_not(
            name in "[A-Za-z0-9_-]{1,12}",
            before in "([^@]{0,8}[^@A-Za-z0-9_-])?",
            joined in "[A-Za-z0-9_-]",
            after in "([^@A-Za-z0-9_-][^@]{0,8})?",
        ) {
            // Execute
            let apart = mentions(&format!("{before}@{name}{after}"));
            let within_a_word = mentions(&format!("{before}{joined}@{name}{after}"));

            // Assert
            prop_assert_eq!(apart.into_iter().collect::<Vec<_>>(), [name]);
            prop_assert!(within_a_word.is_empty());
        }
    }
}
