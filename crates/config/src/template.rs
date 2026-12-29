//! Fills `{{name}}` placeholders in the prompts, messages, and templates that egregore ships or a person writes.

/// Returns `template` with each `{{name}}` placeholder that `values` names replaced by its value, in one pass.
///
/// A value is never read for placeholders, so text quoted from an issue or a comment cannot fill in another field. A
/// placeholder that `values` leaves out stays as written. [`placeholders`] finds it.
#[must_use]
pub fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut filled = String::with_capacity(template.len());
    for piece in (Pieces { rest: template }) {
        match piece {
            Piece::Text(text) => filled.push_str(text),
            Piece::Placeholder { name, written } => {
                filled.push_str(values.iter().find(|(key, _)| *key == name).map_or(written, |(_, value)| *value));
            }
        }
    }
    filled
}

/// Returns the name of each placeholder that [`fill`] looks up in `template`, once each, in order of appearance.
#[must_use]
pub fn placeholders(template: &str) -> Vec<&str> {
    let mut names = Vec::new();
    for piece in (Pieces { rest: template }) {
        if let Piece::Placeholder { name, .. } = piece
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    names
}

/// Lists placeholder `names` as a template writes them, such as `` `{{a}}`, `{{b}}` ``.
#[must_use]
pub fn name_placeholders(names: &[&str]) -> String {
    names.iter().map(|name| format!("`{{{{{name}}}}}`")).collect::<Vec<_>>().join(", ")
}

enum Piece<'a> {
    Text(&'a str),
    Placeholder {
        name: &'a str,
        /// The placeholder with its braces.
        written: &'a str,
    },
}

/// Splits a template into its text and its placeholders, in order.
struct Pieces<'a> {
    rest: &'a str,
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let opening = self.rest.find("{{").unwrap_or(self.rest.len());
        if opening > 0 {
            let (text, rest) = self.rest.split_at(opening);
            self.rest = rest;
            return Some(Piece::Text(text));
        }
        let (braces, opened) = self.rest.split_at("{{".len());
        // A second opening before the closing braces starts the placeholder, so the first is text.
        let named = opened.split_once("}}").filter(|(name, _)| !name.contains("{{") && !name.contains('\n'));
        let Some((name, after)) = named else {
            self.rest = opened;
            return Some(Piece::Text(braces));
        };
        let (written, _) = self.rest.split_at(self.rest.len().saturating_sub(after.len()));
        self.rest = after;
        Some(Piece::Placeholder { name, written })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{fill, name_placeholders, placeholders};

    #[test]
    fn each_named_placeholder_takes_its_value_wherever_it_appears() {
        let template = "{{who}} fixed #{{number}}; thanks, {{who}}.";

        let filled = fill(template, &[("who", "Ada"), ("number", "12")]);

        assert_eq!(filled, "Ada fixed #12; thanks, Ada.");
        assert!(!filled.contains("{{"), "{filled}");
    }

    #[test]
    fn a_value_that_looks_like_a_placeholder_is_inserted_as_written() {
        let template = "{{title}} by {{author}}";

        let filled = fill(template, &[("title", "Rename {{author}}"), ("author", "Ada")]);

        assert_eq!(filled, "Rename {{author}} by Ada");
    }

    #[test]
    fn a_placeholder_without_a_value_stays_so_a_template_test_can_catch_it() {
        let filled = fill("{{known}} and {{unknown}} and {{ unclosed", &[("known", "yes")]);

        assert_eq!(filled, "yes and {{unknown}} and {{ unclosed");
    }

    #[test]
    fn placeholders_are_named_once_each_in_order_of_appearance() {
        // Setup
        let template = "{{b}} {{a}} {{b}} {{ {{c}} {{unclosed";

        // Execute
        let names = placeholders(template);

        // Assert
        assert_eq!(names, ["b", "a", "c"]);
    }

    proptest! {
        #[test]
        fn placeholders_returns_exactly_the_names_that_fill_replaces(
            template in "[{}ab \n]{0,24}",
            other in "[{}ab \n]{0,4}",
        ) {
            // Setup
            let names = placeholders(&template);
            let is_replaced = |name: &str| fill(&template, &[(name, "\u{1}")]).contains('\u{1}');

            // Execute
            let all_replaced = names.iter().all(|name| is_replaced(name));

            // Assert
            prop_assert!(all_replaced, "{names:?}");
            prop_assert_eq!(is_replaced(&other), names.contains(&other.as_str()));
        }
    }

    #[test]
    fn placeholders_are_listed_as_a_template_writes_them() {
        // Setup
        let template = "{{owner}} and {{team}}, then {{owner}}";

        // Execute
        let listed = name_placeholders(&placeholders(template));

        // Assert
        assert_eq!(listed, "`{{owner}}`, `{{team}}`");
    }
}
