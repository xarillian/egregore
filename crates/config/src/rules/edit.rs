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

/// Returns `value` as YAML. A whole number has no fraction, since JSON from the window writes `0` as `0.0`.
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
    let fraction = number.as_f64().unwrap_or(f64::NAN);
    let whole = number.as_i64().or_else(|| (fraction.fract() == 0.0).then(|| format!("{fraction:.0}").parse().ok())?);
    whole.map_or_else(|| Number::from(fraction), Number::from)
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
    let mut found: Vec<Entry> = Vec::new();
    for index in within.clone() {
        let Some(line) = lines.get(index).filter(|line| !is_blank_or_comment(line) && indentation(line) == indent)
        else {
            continue;
        };
        if let Some((written, _)) = split_key(line) {
            found.push(Entry { name: key_name(written), lines: index..index + 1 });
        }
    }
    let starts: Vec<usize> = found.iter().skip(1).map(|entry| entry.lines.start).chain([within.end]).collect();
    for (entry, next) in found.iter_mut().zip(starts) {
        let above_next =
            |line: &&String| is_blank_or_comment(line) && (line.trim().is_empty() || indentation(line) <= indent);
        let value = lines.get(entry.lines.start + 1..next).unwrap_or_default();
        entry.lines.end = next - value.iter().rev().take_while(above_next).count();
    }
    found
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
            (end..end, written(&key, "", value, indent, style)?)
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
    let is_block_text = header.starts_with(['>', '|']);
    // An emptied list has no item left for its comments to belong to.
    let is_emptied = matches!(value, Value::Sequence(items) if items.is_empty());
    if !is_block_text && !is_emptied && rest.iter().any(|line| !split_comment(line).1.is_empty()) {
        return None;
    }
    written(&format!("{key}:"), comment, value, indent, style)
}

/// Returns the lines of a block list that held the lines `old`, with `items` in it. A list that keeps its length keeps
/// the comments of each item. Otherwise the comments of the items that stay are kept.
fn rewritten_items(old: &[String], items: &[Value]) -> Option<Vec<String>> {
    let mut items_of_old = old_items(old)?;
    let same_length = items_of_old.len() == items.len();
    let indent = items_of_old.first().map_or(INDENT, |item| item.indent);
    let mut lines = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let kept = if same_length { Some(index) } else { items_of_old.iter().position(|old| old.value == *item) };
        let Some(old) = kept.and_then(|index| items_of_old.get_mut(index)) else {
            lines.push(format!("{}- {}", " ".repeat(indent), flow(item)));
            continue;
        };
        lines.append(&mut old.above);
        if old.value == *item {
            lines.append(&mut old.lines);
        } else {
            lines.push(format!("{}- {}{}", " ".repeat(indent), flow(item), old.comment));
        }
        // An equal item later in the list gets a line of its own.
        old.value = Value::Null;
    }
    Some(lines)
}

/// One item of a block list, with the comments above it.
#[derive(Debug)]
struct OldItem {
    above: Vec<String>,
    lines: Vec<String>,
    /// The comment that ends its first line, with the spaces before it.
    comment: String,
    indent: usize,
    value: Value,
}

fn old_items(lines: &[String]) -> Option<Vec<OldItem>> {
    let indent = lines.iter().find(|line| !is_blank_or_comment(line)).map(|line| indentation(line))?;
    let mut items: Vec<OldItem> = Vec::new();
    let mut above = Vec::new();
    for line in lines {
        if is_blank_or_comment(line) {
            above.push(line.clone());
        } else if indentation(line) == indent && line.trim_start().starts_with('-') {
            let comment = split_comment(line).1.to_owned();
            let above = std::mem::take(&mut above);
            items.push(OldItem { above, lines: vec![line.clone()], comment, indent, value: Value::Null });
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
    Some(items)
}

/// Returns the lines of the entry `key`, whose first line ends with `comment`.
fn written(key: &str, comment: &str, value: &Value, indent: usize, style: TextStyle) -> Option<Vec<String>> {
    let below = |lines: Vec<String>| {
        lines
            .into_iter()
            .map(move |line| if line.is_empty() { line } else { format!("{}{line}", " ".repeat(indent + INDENT)) })
    };
    let (header, lines) = match value {
        Value::String(text) => match style {
            TextStyle::Folded => (" >-".to_owned(), folded(text, LINE_WIDTH.saturating_sub(indent + INDENT))?),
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
    Some([format!("{key}{header}{comment}")].into_iter().chain(below(lines)).collect())
}

/// Returns `text` wrapped to `width`, or `None` when a folded block would not give it back. Two spaces in a row never
/// break, since folding turns a line break into one space.
fn folded(text: &str, width: usize) -> Option<Vec<String>> {
    if text.is_empty() || text.contains(['\n', '\r', '\t']) || text.starts_with(' ') || text.ends_with(' ') {
        return None;
    }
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
    Some(lines)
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
    let mut quote = None;
    let mut escaped = false;
    for (index, c) in line.char_indices() {
        let is_quoted = quote.is_some();
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if c == '\\' => escaped = true,
            Some(open) if c == open => quote = None,
            None if matches!(c, '"' | '\'') && line.get(..index)?.trim().is_empty() => quote = Some(c),
            Some(_) | None => {}
        }
        if c == ':' && !is_quoted {
            let after = line.get(index + 1..)?;
            if after.is_empty() || after.starts_with([' ', '\t']) {
                return Some((line.get(..index)?, after));
            }
        }
    }
    None
}

fn key_name(written: &str) -> String {
    let written = written.trim();
    serde_yaml_ng::from_str(written).unwrap_or_else(|_| written.to_owned())
}

/// Splits `text` before the comment that ends it, which keeps the spaces before its `#`.
fn split_comment(text: &str) -> (&str, &str) {
    let mut quote = None;
    let mut before = ' ';
    for (index, c) in text.char_indices() {
        match quote {
            Some(open) if c == open && before != '\\' => quote = None,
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
