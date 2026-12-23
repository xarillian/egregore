//! Console layout of the structured daemon log: one stamped line for each record, wrapped to the width.

const WIDTH: usize = 100;
const CONTINUATION_INDENT: &str = "    ";

/// Returns the console text for a record stamped at `stamp`.
pub(super) fn render(stamp: &str, sentences: &[String]) -> String {
    let mut text = wrap(&format!("{stamp} {}", sentences.join(" "))).join("\n");
    text.push('\n');
    text
}

fn wrap(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut has_word = false;
    for word in text.split_whitespace() {
        if has_word && columns(&line) + 1 + columns(word) > WIDTH {
            lines.push(std::mem::replace(&mut line, CONTINUATION_INDENT.to_owned()));
            has_word = false;
        }
        if has_word {
            line.push(' ');
        }
        line.push_str(word);
        has_word = true;
    }
    lines.push(line);
    lines
}

fn columns(text: &str) -> usize {
    text.chars().count()
}

#[cfg(test)]
mod tests {
    use super::{WIDTH, columns, render};

    #[test]
    fn a_record_wider_than_the_console_goes_on_in_indented_lines_and_loses_no_word() {
        // Setup
        let sentences = [vec!["word"; 60].join(" "), "end.".to_owned()];

        // Execute
        let text = render("12:00", &sentences);

        // Assert
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].starts_with("12:00 word ") && text.ends_with("word end.\n"), "{text}");
        assert!(lines[1..].iter().all(|line| line.starts_with("    word")), "{text}");
        assert!(lines[..3].iter().all(|line| columns(line) <= WIDTH && columns(line) + 5 > WIDTH), "{text}");
        assert_eq!(text.split_whitespace().count(), 62);
    }
}
