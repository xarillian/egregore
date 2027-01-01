//! Changes one key of a rule file and keeps the rest of the file as its author wrote it.
//!
//! No YAML library in use keeps comments, so this edits the lines of the file. It reads the result back afterwards, and
//! refuses a change that did anything else than set the key.

use std::ops::Range;

use serde_yaml_ng::{Mapping, Number, Value};

use super::mapping;
use crate::error::{Error, Result};

/// The widest line that a wrapped text gets, with its indentation.
const LINE_WIDTH: usize = 110;

/// Spaces that a level of a new entry is indented by.
const INDENT: usize = 2;

/// Words that a YAML 1.1 parser reads as a boolean, so they are written in quotes.
const YAML_1_1_BOOLEANS: [&str; 6] = ["yes", "no", "on", "off", "y", "n"];

/// How a text is written. A later style holds texts that an earlier one cannot.
#[derive(Debug, Clone, Copy)]
enum TextStyle {
    /// `>-`, wrapped at [`LINE_WIDTH`].
    Folded,
    /// `|-`, which keeps line breaks.
    Literal,
    /// A quoted string on one line.
    Quoted,
}

/// Sets the value at `key` in the rule file `text`, or removes it when `value` is `None`. `key` names a key of the file,
/// or a key in one of its tables, such as `["criteria", "yes"]`. Comments, order, and every other value stay. An empty
/// `text` counts as a new file.
///
/// # Errors
///
/// Returns [`Error::Classifier`] when `text` is not YAML, and when the file is in a form that this cannot change without
/// changing something else, such as a flow mapping.
pub fn with_rule_value(text: &str, key: &[String], value: Option<&serde_json::Value>) -> Result<String> {
    let value = value.map(yaml_value);
    let expected = expected(mapping(text)?, key, value.as_ref())?;
    [TextStyle::Folded, TextStyle::Literal, TextStyle::Quoted]
        .into_iter()
        .filter_map(|style| edited(text, key, value.as_ref(), style))
        .find(|edited| mapping(edited).is_ok_and(|written| written == expected))
        .ok_or_else(|| {
            Error::Classifier(format!(
                "cannot change `{}` without changing more of the file: edit the file by hand",
                key.join(".")
            ))
        })
}

/// Returns the keys that the file has after the change.
fn expected(mut file: Mapping, key: &[String], value: Option<&Value>) -> Result<Mapping> {
    match key {
        [name] => set(&mut file, name, value),
        [table, name] => {
            let table = file.entry(table.as_str().into()).or_insert_with(|| Value::Mapping(Mapping::new()));
            let table = table.as_mapping_mut().ok_or_else(|| misplaced(key))?;
            set(table, name, value);
        }
        _ => return Err(misplaced(key)),
    }
    Ok(file)
}

fn set(table: &mut Mapping, name: &str, value: Option<&Value>) {
    match value {
        Some(value) => drop(table.insert(name.into(), value.clone())),
        None => drop(table.remove(name)),
    }
}

fn misplaced(key: &[String]) -> Error {
    Error::Classifier(format!("a rule file has no place for `{}`", key.join(".")))
}

/// Returns `value` as YAML.
pub(super) fn yaml_value(value: &serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(flag) => Value::Bool(*flag),
        serde_json::Value::Number(number) => Value::Number(yaml_number(number)),
        serde_json::Value::String(text) => Value::String(text.clone()),
        serde_json::Value::Array(items) => Value::Sequence(items.iter().map(yaml_value).collect()),
        serde_json::Value::Object(entries) => {
            Value::Mapping(entries.iter().map(|(name, value)| (name.as_str().into(), yaml_value(value))).collect())
        }
    }
}

fn yaml_number(number: &serde_json::Number) -> Number {
    number
        .as_i64()
        .map(Number::from)
        .or_else(|| number.as_u64().map(Number::from))
        .unwrap_or_else(|| Number::from(number.as_f64().unwrap_or(f64::NAN)))
}

/// Returns `text` with the change, or `None` when `style` cannot hold the value or the file has no lines to change.
fn edited(text: &str, key: &[String], value: Option<&Value>, style: TextStyle) -> Option<String> {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let whole = 0..lines.len();
    match key {
        [name] => change(&mut lines, whole, 0, name, value, style)?,
        [table, name] => {
            let found = entries(&lines, whole.clone(), 0).into_iter().find(|entry| entry.name == *table);
            let inside = match found {
                Some(entry) => entry.lines.start + 1..entry.lines.end,
                None => {
                    let end = lines.len();
                    lines.push(format!("{}:", plain_or_quoted(table)));
                    end + 1..end + 1
                }
            };
            let indent = lines
                .get(inside.clone())?
                .iter()
                .find(|line| !is_blank_or_comment(line))
                .map_or(INDENT, |line| indentation(line));
            change(&mut lines, inside, indent, name, value, style)?;
        }
        _ => return None,
    }
    let mut changed = lines.join(newline);
    if !changed.is_empty() && (text.is_empty() || text.ends_with('\n')) {
        changed.push_str(newline);
    }
    Some(changed)
}

/// A key and the lines it owns: its own line, and every line of its value. A comment or a blank line above the next key
/// belongs to that key.
#[derive(Debug)]
struct Entry {
    name: String,
    lines: Range<usize>,
}

/// Returns the keys that `lines` holds in `within`, at `indent` spaces.
fn entries(lines: &[String], within: Range<usize>, indent: usize) -> Vec<Entry> {
    let starts: Vec<(String, usize)> = within
        .clone()
        .filter_map(|index| {
            let line = lines.get(index).filter(|line| !is_blank_or_comment(line) && indentation(line) == indent)?;
            Some((key_name(split_key(line)?.0), index))
        })
        .collect();
    let ends: Vec<usize> = starts.iter().skip(1).map(|(_, start)| *start).chain([within.end]).collect();
    let above_next =
        |line: &&String| is_blank_or_comment(line) && (line.trim().is_empty() || indentation(line) <= indent);
    starts
        .into_iter()
        .zip(ends)
        .map(|((name, start), next)| {
            let value = lines.get(start + 1..next).unwrap_or_default();
            Entry { name, lines: start..next - value.iter().rev().take_while(above_next).count() }
        })
        .collect()
}

fn change(
    lines: &mut Vec<String>,
    within: Range<usize>,
    indent: usize,
    name: &str,
    value: Option<&Value>,
    style: TextStyle,
) -> Option<()> {
    let found = entries(lines, within.clone(), indent);
    let entry = found.iter().find(|entry| entry.name == name);
    let (replaced, new) = match (entry, value) {
        (None, None) => return Some(()),
        (Some(entry), None) => (entry.lines.clone(), Vec::new()),
        (Some(entry), Some(value)) => {
            let old: Vec<String> = lines.get(entry.lines.clone())?.to_vec();
            (entry.lines.clone(), rewritten(&old, indent, value, style)?)
        }
        (None, Some(value)) => {
            let end = found.last().map_or(within.end, |last| if indent == 0 { within.end } else { last.lines.end });
            let key = format!("{}{}:", " ".repeat(indent), plain_or_quoted(name));
            (end..end, written(&key, "", value, indent, style))
        }
    };
    drop(lines.splice(replaced, new));
    Some(())
}

/// Returns the lines of an entry whose lines were `old`, with `value` in place of its value.
fn rewritten(old: &[String], indent: usize, value: &Value, style: TextStyle) -> Option<Vec<String>> {
    let (first, rest) = old.split_first()?;
    let (key, header) = split_key(first)?;
    let (header, comment) = split_comment(header);
    if header.is_empty()
        && let Value::Sequence(items) = value
        && !items.is_empty()
        && let Some(items) = rewritten_items(rest, items)
    {
        return Some([vec![first.clone()], items].concat());
    }
    let is_block_text = opens_block_text(header);
    // An emptied list has no item left for its comments to belong to.
    let is_emptied = matches!(value, Value::Sequence(items) if items.is_empty());
    if !is_block_text && !is_emptied && has_comment(rest) {
        return None;
    }
    Some(written(&format!("{key}:"), comment, value, indent, style))
}

/// Returns the lines of a block list that held the lines `old`, with `items` in it. An item that stays keeps its
/// comments, and so does one whose value changes in place. Comments below the last item stay at the end.
///
/// Returns `None` when `old` is no block list, or when a comment inside an item that changes would go.
fn rewritten_items(old: &[String], items: &[Value]) -> Option<Vec<String>> {
    let OldList { indent, items: old, foot } = old_list(old)?;
    let keeps_length = old.len() == items.len();
    let indent = " ".repeat(indent);
    let mut left: Vec<Option<OldItem>> = old.into_iter().map(Some).collect();
    let unchanged: Vec<Option<OldItem>> = items.iter().map(|item| take_equal(&mut left, item)).collect();
    let mut lines = Vec::new();
    for ((index, item), unchanged) in items.iter().enumerate().zip(unchanged) {
        if let Some(old) = unchanged {
            lines.extend(old.above.into_iter().chain(old.lines));
            continue;
        }
        let changed = left.get_mut(index).filter(|_| keeps_length).and_then(Option::take);
        if changed.as_ref().is_some_and(OldItem::has_comment_below_its_first_line) {
            return None;
        }
        let (above, comment) = changed.map(|old| (old.above, old.comment)).unwrap_or_default();
        lines.extend(above);
        lines.push(format!("{indent}- {}{comment}", flow(item)));
    }
    lines.extend(foot);
    Some(lines)
}

/// Takes the first of `items` that holds `value`.
fn take_equal(items: &mut [Option<OldItem>], value: &Value) -> Option<OldItem> {
    items.iter_mut().find(|item| item.as_ref().is_some_and(|item| item.value == *value))?.take()
}

/// Returns whether `value` starts a text in which a `#` is no comment.
fn opens_block_text(value: &str) -> bool {
    value.trim_start().starts_with(['>', '|'])
}

fn has_comment(lines: &[String]) -> bool {
    lines.iter().any(|line| !split_comment(line).1.is_empty())
}

struct OldList {
    indent: usize,
    items: Vec<OldItem>,
    /// The comments below the last item.
    foot: Vec<String>,
}

/// One item of a block list, with the comments above it.
#[derive(Debug)]
struct OldItem {
    above: Vec<String>,
    lines: Vec<String>,
    /// The comment that ends its first line, with the spaces before it.
    comment: String,
    value: Value,
}

impl OldItem {
    fn has_comment_below_its_first_line(&self) -> bool {
        !self.is_block_text() && self.lines.get(1..).is_some_and(has_comment)
    }

    /// Returns whether `line`, which follows the item's lines, belongs to its block text, where a `#` starts no
    /// comment.
    fn has_block_text_line(&self, line: &str) -> bool {
        let first_of_text = self.lines.iter().skip(1).find(|line| !line.trim().is_empty());
        let dash = self.lines.first().map_or(0, |line| indentation(line));
        let least = first_of_text.map_or(dash + 1, |line| indentation(line));
        self.is_block_text() && !line.trim().is_empty() && indentation(line) >= least
    }

    fn is_block_text(&self) -> bool {
        self.lines.first().and_then(|line| line.trim_start().strip_prefix('-')).is_some_and(opens_block_text)
    }
}

fn old_list(lines: &[String]) -> Option<OldList> {
    let indent = lines.iter().find(|line| !is_blank_or_comment(line)).map(|line| indentation(line))?;
    let mut items: Vec<OldItem> = Vec::new();
    let mut above = Vec::new();
    for line in lines {
        let is_text = items.last().is_some_and(|item| item.has_block_text_line(line));
        if is_blank_or_comment(line) && !is_text {
            above.push(line.clone());
        } else if indentation(line) == indent && line.trim_start().starts_with('-') {
            let comment = split_comment(line).1.to_owned();
            let above = std::mem::take(&mut above);
            items.push(OldItem { above, lines: vec![line.clone()], comment, value: Value::Null });
        } else {
            let item = items.last_mut()?;
            item.lines.append(&mut above);
            item.lines.push(line.clone());
        }
    }
    for item in &mut items {
        let parsed: Vec<Value> = serde_yaml_ng::from_str(&item.lines.join("\n")).ok()?;
        item.value = parsed.into_iter().next()?;
    }
    Some(OldList { indent, items, foot: above })
}

/// Returns the lines of the entry `key`, whose first line ends with `comment`.
fn written(key: &str, comment: &str, value: &Value, indent: usize, style: TextStyle) -> Vec<String> {
    let below = |lines: Vec<String>| {
        lines
            .into_iter()
            .map(move |line| if line.is_empty() { line } else { format!("{}{line}", " ".repeat(indent + INDENT)) })
    };
    let (header, lines) = match value {
        Value::String(text) => match style {
            TextStyle::Folded => (" >-".to_owned(), folded(text, LINE_WIDTH.saturating_sub(indent + INDENT))),
            TextStyle::Literal => (" |-".to_owned(), text.split('\n').map(str::to_owned).collect()),
            TextStyle::Quoted => (format!(" {}", quoted(text)), Vec::new()),
        },
        Value::Sequence(items) if items.iter().any(Value::is_mapping) => {
            (String::new(), items.iter().map(|item| format!("- {}", flow(item))).collect())
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Sequence(_) | Value::Mapping(_) | Value::Tagged(_) => {
            (format!(" {}", flow(value)), Vec::new())
        }
    };
    [format!("{key}{header}{comment}")].into_iter().chain(below(lines)).collect()
}

/// Returns `text` wrapped to `width`. Two spaces in a row never break, since folding turns a line break into one space.
/// A text with line breaks of its own does not read back from these lines, and gets another [`TextStyle`].
fn folded(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut after_gap = true;
    for word in text.split(' ') {
        match lines.last_mut() {
            Some(line) if after_gap || word.is_empty() || line.chars().count() + 1 + word.chars().count() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
        after_gap = word.is_empty();
    }
    lines
}

/// Returns `value` on one line.
fn flow(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => plain_or_quoted(text),
        Value::Sequence(items) => format!("[{}]", items.iter().map(flow).collect::<Vec<_>>().join(", ")),
        Value::Mapping(entries) => {
            let entries: Vec<String> =
                entries.iter().map(|(key, value)| format!("{}: {}", flow(key), flow(value))).collect();
            format!("{{{}}}", entries.join(", "))
        }
        Value::Tagged(tagged) => flow(&tagged.value),
    }
}

fn plain_or_quoted(text: &str) -> String {
    let is_word = text.starts_with(|first: char| first.is_ascii_alphabetic())
        && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '.'))
        && !YAML_1_1_BOOLEANS.contains(&text.to_ascii_lowercase().as_str())
        && serde_yaml_ng::from_str::<Value>(text).is_ok_and(|read| read.is_string());
    if is_word { text.to_owned() } else { quoted(text) }
}

fn quoted(text: &str) -> String {
    let mut quoted = String::from('"');
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}') => {
                quoted.push_str(&format!("\\u{:04X}", u32::from(c)));
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

fn is_blank_or_comment(line: &str) -> bool {
    let line = line.trim_start();
    line.is_empty() || line.starts_with('#')
}

fn indentation(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

/// Splits `line` at the colon after its key, or returns `None` when it starts no entry.
fn split_key(line: &str) -> Option<(&str, &str)> {
    line.match_indices(':').find_map(|(index, _)| {
        let (key, after) = (line.get(..index)?, line.get(index + 1..)?);
        let ends_key = after.is_empty() || after.starts_with([' ', '\t']);
        (ends_key && !is_in_open_quote(key)).then_some((key, after))
    })
}

/// Returns whether `key` is the start of a quoted key, up to a colon inside its quotes.
fn is_in_open_quote(key: &str) -> bool {
    let key = key.trim();
    key.starts_with(['"', '\'']) && serde_yaml_ng::from_str::<String>(key).is_err()
}

fn key_name(written: &str) -> String {
    let written = written.trim();
    serde_yaml_ng::from_str(written).unwrap_or_else(|_| written.to_owned())
}

/// Splits `text` before the comment that ends it, which keeps the spaces before its `#`.
fn split_comment(text: &str) -> (&str, &str) {
    let mut quote = None;
    let mut before = ' ';
    let mut chars = text.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        match quote {
            // A backslash escapes in double quotes alone, and a doubled quote stands for one in single quotes.
            Some('"') if c == '\\' => drop(chars.next()),
            Some('\'') if c == '\'' && chars.next_if(|(_, next)| *next == '\'').is_some() => {}
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if c == '#' && before.is_whitespace() => {
                let value = text.get(..index).unwrap_or_default().trim_end();
                return (value.trim_start(), text.get(value.len()..).unwrap_or_default());
            }
            None if matches!(c, '"' | '\'') && (before.is_whitespace() || matches!(before, '[' | '{' | ',')) => {
                quote = Some(c);
            }
            None => {}
        }
        before = c;
    }
    (text.trim(), "")
}
