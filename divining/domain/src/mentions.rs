//! `@name` mentions, which wake the agent or notify the operator they name.

use std::collections::BTreeSet;

/// Returns the names `text` mentions as `@name`. A name is ASCII letters, digits, `-`, and `_`. An `@` that follows a
/// name character, as in an email address, mentions no one.
#[must_use]
pub fn mentions(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut reading: Option<String> = None;
    let mut after_name_char = false;
    // A trailing space ends a mention that runs to the end of the text.
    for ch in text.chars().chain(std::iter::once(' ')) {
        if let Some(name) = reading.as_mut() {
            if is_name_char(ch) {
                name.push(ch);
                continue;
            }
            if let Some(name) = reading.take().filter(|name| !name.is_empty()) {
                found.insert(name);
            }
        }
        if ch == '@' && !after_name_char {
            reading = Some(String::new());
            continue;
        }
        after_name_char = is_name_char(ch);
    }
    found
}

const fn is_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'
}

#[cfg(test)]
mod tests {
    use super::mentions;

    #[test]
    fn mentions_are_names_after_an_at_sign_but_not_email_addresses() {
        // Setup
        let text = "@aeon, can 421-ldthmrgp ask @xarillian? Mail ops@example.com. @ alone, @ldthmrgp: done";

        // Execute
        let named = mentions(text);

        // Assert
        assert_eq!(named.into_iter().collect::<Vec<_>>(), ["aeon", "ldthmrgp", "xarillian"]);
    }
}
