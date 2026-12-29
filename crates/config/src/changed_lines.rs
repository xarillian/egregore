//! The lines that a change of a file adds and removes, for a person to read before they save it.

use serde::Serialize;

/// The most pairs of lines that are compared. Above it, a changed region counts as replaced whole.
const MAX_COMPARED_PAIRS: usize = 4_000_000;

/// What a [`ChangedLine`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LineKind {
    /// The header of the TOML table that holds the lines after it. The change leaves the header as it was.
    Table,
    Added,
    Removed,
}

/// One line of a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedLine {
    pub kind: LineKind,
    pub text: String,
}

/// Whether a file has tables that a line can belong to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tables {
    Toml,
    None,
}

/// Returns the lines that `after` lacks of `before`, and the lines it has over it, in the order of the file. A line that
/// moved is removed and added.
#[must_use]
pub fn changed_lines(before: &str, after: &str, tables: Tables) -> Vec<ChangedLine> {
    let (before, after): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    let mut found = Vec::new();
    let mut shown_table = None;
    for (kind, text, table) in differences(&before, &after, tables) {
        let is_header = is_toml_header(text, tables);
        if !is_header && table.is_some() && table != shown_table {
            found.extend(table.clone().map(|text| ChangedLine { kind: LineKind::Table, text }));
        }
        shown_table = if is_header { Some(header_of(text)) } else { table };
        found.push(ChangedLine { kind, text: text.to_owned() });
    }
    found
}

/// Returns each changed line with the header of its table.
fn differences<'a>(before: &[&'a str], after: &[&'a str], tables: Tables) -> Vec<(LineKind, &'a str, Option<String>)> {
    let start = before.iter().zip(after).take_while(|(old, new)| old == new).count();
    let most_shared = before.len().min(after.len()) - start;
    let end = before.iter().rev().zip(after.iter().rev()).take(most_shared).take_while(|(old, new)| old == new).count();
    let old = before.get(start..before.len() - end).unwrap_or_default();
    let new = after.get(start..after.len() - end).unwrap_or_default();
    let common = CommonLines::of(old, new);
    let (mut old_at, mut new_at) = (0, 0);
    let mut found = Vec::new();
    loop {
        match (old.get(old_at), new.get(new_at)) {
            (Some(removed), Some(added)) if common.is_common(removed, added) => {
                old_at += 1;
                new_at += 1;
            }
            (Some(removed), added) if added.is_none() || common.keeps_after_removing(old_at, new_at) => {
                found.push((LineKind::Removed, *removed, table_at(before, start + old_at, tables)));
                old_at += 1;
            }
            (_, Some(added)) => {
                found.push((LineKind::Added, *added, table_at(after, start + new_at, tables)));
                new_at += 1;
            }
            (Some(_) | None, None) => return found,
        }
    }
}

/// How many lines the ends of two texts have in common, from each pair of lines on.
struct CommonLines {
    /// Row by row, one column more than the second text has lines. Empty when the texts are too long to compare.
    lengths: Vec<u32>,
    columns: usize,
}

impl CommonLines {
    fn of(old: &[&str], new: &[&str]) -> Self {
        let columns = new.len() + 1;
        if old.len().saturating_mul(new.len()) > MAX_COMPARED_PAIRS {
            return Self { lengths: Vec::new(), columns };
        }
        let mut common = Self { lengths: vec![0; (old.len() + 1) * columns], columns };
        for (row, old) in old.iter().enumerate().rev() {
            for (column, new) in new.iter().enumerate().rev() {
                let length = if old == new {
                    common.at(row + 1, column + 1) + 1
                } else {
                    common.at(row + 1, column).max(common.at(row, column + 1))
                };
                if let Some(cell) = common.lengths.get_mut(row * columns + column) {
                    *cell = length;
                }
            }
        }
        common
    }

    fn at(&self, row: usize, column: usize) -> u32 {
        self.lengths.get(row * self.columns + column).copied().unwrap_or(0)
    }

    fn is_common(&self, old: &str, new: &str) -> bool {
        !self.lengths.is_empty() && old == new
    }

    /// Returns whether removing the old line at `row` keeps as many lines as adding the new line at `column` does.
    fn keeps_after_removing(&self, row: usize, column: usize) -> bool {
        self.at(row + 1, column) >= self.at(row, column + 1)
    }
}

/// Returns the header of the table that holds the line at `index`.
fn table_at(lines: &[&str], index: usize, tables: Tables) -> Option<String> {
    let above = lines.get(..index)?;
    let at = above.iter().rposition(|line| is_toml_header(line, tables))?;
    let header = header_of(lines.get(at)?);
    if !header.starts_with("[[") {
        return Some(header);
    }
    // Entries of a list share a header, so the first key of the entry tells which one it is.
    let first_key = lines.get(at + 1).filter(|line| line.contains('=') && at + 1 != index);
    Some(first_key.map_or_else(|| header.clone(), |key| format!("{header} {}", key.trim())))
}

fn is_toml_header(line: &str, tables: Tables) -> bool {
    tables == Tables::Toml && line.starts_with('[') && header_of(line).ends_with(']') && !line.contains("\",")
}

/// Returns a header line without the comment after it.
fn header_of(line: &str) -> String {
    line.split_once(" #").map_or(line, |(header, _)| header).trim_end().to_owned()
}

#[cfg(test)]
mod tests;
