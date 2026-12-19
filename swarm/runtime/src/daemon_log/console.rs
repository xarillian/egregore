//! Console layout of the structured daemon log: each pass is a block of indented lines under a stamped header.

use egregore_contracts::LogBlock;

const WIDTH: usize = 100;
const BODY_INDENT: &str = "  ";
const CONTINUATION_INDENT: &str = "    ";

/// Lays out structured log records for the console, remembering whether a pass block is open.
#[derive(Debug, Default)]
pub(super) struct ConsoleLayout {
    in_pass: bool,
}

impl ConsoleLayout {
    /// Returns the console text for a record stamped at `stamp` with `block` boundary and `sentences`.
    pub(super) fn render(&mut self, stamp: &str, block: LogBlock, sentences: &[String]) -> String {
        let opens = block == LogBlock::PassStart;
        let closes = block == LogBlock::PassEnd;
        let lines = if self.in_pass && !opens { body(sentences) } else { header(stamp, sentences) };
        self.in_pass = opens || (self.in_pass && !closes);

        let mut text = lines.join("\n");
        text.push('\n');
        if closes {
            text.push('\n');
        }
        text
    }
}

fn header(stamp: &str, sentences: &[String]) -> Vec<String> {
    wrap(&format!("{stamp} {}", sentences.join(" ")), "")
}

fn body(sentences: &[String]) -> Vec<String> {
    sentences.iter().flat_map(|sentence| wrap(sentence, BODY_INDENT)).collect()
}

fn wrap(text: &str, indent: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = indent.to_owned();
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
