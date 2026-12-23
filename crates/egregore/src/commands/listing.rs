//! The block layout `egregore hook list` and `egregore prompt list` share.

/// Returns `name` on a line of its own, then one indented line for each labelled field.
pub(crate) fn entry(name: &str, fields: &[(&str, &str)]) -> String {
    let mut block = name.to_owned();
    for (label, value) in fields {
        block.push_str(&format!("\n  {:<8} {value}", format!("{label}:")));
    }
    block
}

#[cfg(test)]
mod tests {
    use super::entry;

    #[test]
    fn an_entry_lines_up_its_fields_under_its_name() {
        // Execute
        let block = entry("guard", &[("When", "Before a file edit"), ("Purpose", "Refuses it")]);

        // Assert
        assert_eq!(block, "guard\n  When:    Before a file edit\n  Purpose: Refuses it");
    }
}
