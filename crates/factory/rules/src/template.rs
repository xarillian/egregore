//! Fills `{{name}}` placeholders in the prompt and message templates the factory ships.

/// Returns `template` with each `{{name}}` placeholder that `values` names replaced by its value, in one pass.
///
/// A value is never read for placeholders, so text quoted from an issue or a comment cannot fill in another field. A
/// placeholder that `values` leaves out stays as written, which a template's own test catches.
#[must_use]
pub fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut filled = String::with_capacity(template.len());
    let mut rest = template;
    while let Some((before, opened)) = rest.split_once("{{") {
        filled.push_str(before);
        let named = opened
            .split_once("}}")
            .and_then(|(name, after)| values.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value, after)));
        match named {
            Some((value, after)) => {
                filled.push_str(value);
                rest = after;
            }
            None => {
                filled.push_str("{{");
                rest = opened;
            }
        }
    }
    filled.push_str(rest);
    filled
}

#[cfg(test)]
mod tests {
    use super::fill;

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
}
