//! Searching a terminal's text, a part of its history at a time.
//!
//! The rows in the history don't change, so their matches are kept. The rows on the screen are
//! searched again after each write.

use std::collections::VecDeque;
use std::ops::Range;

use crate::grid::Dimensions;
use crate::index::{Column, Line};
use crate::screen::is_wide;
use crate::term::Term;
use crate::term::cell::LineLength;

/// How much history one step searches, so a search never stalls the window.
const ROWS_PER_STEP: u64 = 1000;
/// How far to follow a wrapped line to its start. A match in a longer line can be missed where two
/// steps meet.
const MAX_WRAPPED_ROWS: u64 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchSpan {
    pub row: u16,
    pub start: u16,
    pub end: u16,
    pub selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchProgress {
    pub total: usize,
    /// Zero-based index, from the newest match to the oldest.
    pub selected: Option<usize>,
    pub complete: bool,
}

impl Default for SearchProgress {
    fn default() -> Self {
        Self { total: 0, selected: None, complete: true }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchStep {
    /// To the next older match.
    Next,
    Previous,
}

/// A cell of the text ever written: rows count from the first one, also after it left the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    row: u64,
    column: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Match {
    start: Position,
    end: Position,
}

#[derive(Default)]
pub struct Search {
    /// In lowercase. Empty while there is nothing to search for.
    needle: String,
    /// The numbering of the rows that the matches use.
    epoch: u64,
    /// The rows whose matches are in `history`.
    searched: Range<u64>,
    history: VecDeque<Match>,
    screen: Vec<Match>,
    selected: Option<Match>,
}

impl Search {
    pub fn set_needle(&mut self, needle: &str, term: &Term) {
        *self = Self { needle: needle.to_lowercase(), ..Self::default() };
        self.restart(term);
    }

    pub fn is_active(&self) -> bool {
        !self.needle.is_empty()
    }

    fn restart(&mut self, term: &Term) {
        let start = history_end(term);
        self.epoch = term.epoch;
        self.searched = start..start;
        self.history.clear();
        self.selected = None;
        self.update(term);
    }

    /// Takes in what was written since the last call.
    pub fn update(&mut self, term: &Term) {
        if !self.is_active() {
            return;
        }
        let end = history_end(term);
        if self.epoch != term.epoch {
            return self.restart(term);
        }
        let first = term.first_row();
        while self.history.front().is_some_and(|found| found.start.row < first) {
            self.history.pop_front();
        }
        self.searched = self.searched.start.max(first)..self.searched.end.max(first);
        if self.searched.end < end {
            self.history.extend(self.matches_in(term, self.searched.end..end));
            self.searched.end = end;
        }
        self.screen = self.matches_in(term, self.searched.end..first + rows(term));
        if self.selected.is_some() && self.selected_index().is_none() {
            self.selected = None;
        }
    }

    /// Searches the next part of the history, from new to old.
    pub fn step(&mut self, term: &Term) {
        self.update(term);
        let first = term.first_row();
        if !self.is_active() || self.searched.start <= first {
            return;
        }
        let from = line_start(term, self.searched.start.saturating_sub(ROWS_PER_STEP).max(first));
        for found in self.matches_in(term, from..self.searched.start).into_iter().rev() {
            self.history.push_front(found);
        }
        self.searched.start = from;
    }

    pub fn progress(&self, term: &Term) -> SearchProgress {
        if !self.is_active() {
            return SearchProgress::default();
        }
        SearchProgress {
            total: self.total(),
            selected: self.selected_index(),
            complete: self.searched.start <= term.first_row(),
        }
    }

    fn total(&self) -> usize {
        self.history.len() + self.screen.len()
    }

    /// The match at `index`, from the newest to the oldest.
    fn get(&self, index: usize) -> Option<Match> {
        let position = self.total().checked_sub(index + 1)?;
        match position.checked_sub(self.history.len()) {
            Some(position) => self.screen.get(position).copied(),
            None => self.history.get(position).copied(),
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected?;
        let position = match self.history.binary_search_by_key(&selected.start, |found| found.start) {
            Ok(position) => position,
            Err(_) => {
                self.history.len() + self.screen.binary_search_by_key(&selected.start, |found| found.start).ok()?
            }
        };
        Some(self.total() - 1 - position)
    }

    /// Selects another match and returns its row, counted from the top of the history. Goes around
    /// at both ends.
    pub fn select(&mut self, step: SearchStep, term: &Term) -> Option<u64> {
        let total = self.total();
        let last = total.checked_sub(1)?;
        let index = match (step, self.selected_index()) {
            (SearchStep::Next, None) => 0,
            (SearchStep::Next, Some(index)) => (index + 1) % total,
            (SearchStep::Previous, None | Some(0)) => last,
            (SearchStep::Previous, Some(index)) => index - 1,
        };
        self.selected = self.get(index);
        self.selected.map(|found| found.start.row - term.first_row())
    }

    /// The matches in the viewport, a span for each row they touch.
    pub fn spans(&self, term: &Term) -> Vec<SearchSpan> {
        let top = term.row_number(term.viewport_top());
        let last_column = u16::try_from(term.last_column().0).unwrap_or(u16::MAX);
        let viewport = (top..).zip(0u16..).take(term.screen_lines());
        let mut spans = Vec::new();
        for (row, y) in viewport {
            let from = self.history.partition_point(|found| found.end.row < row);
            let on_row = self.history.range(from..).chain(&self.screen).take_while(|found| found.start.row <= row);
            spans.extend(on_row.filter(|found| found.end.row >= row).map(|found| SearchSpan {
                row: y,
                start: if found.start.row == row { found.start.column } else { 0 },
                end: if found.end.row == row { found.end.column } else { last_column },
                selected: self.selected == Some(*found),
            }));
        }
        spans
    }

    /// The matches in `rows`, from top to bottom. Follows wrapped lines.
    fn matches_in(&self, term: &Term, rows: Range<u64>) -> Vec<Match> {
        let mut found = Vec::new();
        let mut line = LineText::default();
        for row in rows.clone() {
            line.push_row(term, row);
            if !term.wraps(term.line_number(row)) || row + 1 == rows.end {
                line.find(&self.needle, &mut found);
                line = LineText::default();
            }
        }
        found
    }
}

/// The text of a line in lowercase, and the cells its characters are in.
#[derive(Default)]
struct LineText {
    text: String,
    /// The byte where each cell's text starts, with the cell's first and last column.
    cells: Vec<(usize, u64, u16, u16)>,
}

impl LineText {
    fn push_row(&mut self, term: &Term, number: u64) {
        let row = &term.grid()[term.line_number(number)];
        let mut text = String::new();
        for (column, x) in (0..row.line_length().0).map(Column).zip(0u16..) {
            text.clear();
            row[column].push_text(&mut text);
            if text.is_empty() {
                continue;
            }
            self.cells.push((self.text.len(), number, x, x + u16::from(is_wide(row, column))));
            self.text.extend(text.chars().flat_map(char::to_lowercase));
        }
    }

    fn find(&self, needle: &str, found: &mut Vec<Match>) {
        let cell_at = |byte: usize| self.cells.get(self.cells.partition_point(|cell| cell.0 <= byte).saturating_sub(1));
        found.extend(self.text.match_indices(needle).filter_map(|(byte, text)| {
            let (_, first_row, first, _) = *cell_at(byte)?;
            let (_, last_row, _, last) = *cell_at(byte + text.len() - 1)?;
            Some(Match {
                start: Position { row: first_row, column: first },
                end: Position { row: last_row, column: last },
            })
        }));
    }
}

fn rows(term: &Term) -> u64 {
    term.total_lines() as u64
}

/// The row where the history ends for a search: the start of the line that the screen begins with.
fn history_end(term: &Term) -> u64 {
    line_start(term, term.row_number(Line(0)))
}

fn line_start(term: &Term, row: u64) -> u64 {
    let first = term.first_row().max(row.saturating_sub(MAX_WRAPPED_ROWS));
    (first..row).rev().find(|above| !term.wraps(term.line_number(*above))).map_or(first, |above| above + 1)
}
