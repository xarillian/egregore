//! Where words, lines, and written text start and end.

use super::Term;
use super::cell::{Flags, LineLength};
use crate::grid::Dimensions;
use crate::index::{Column, Line, Point};
use crate::selection::Selection;

/// What ends a word, as in Ghostty.
const WORD_BOUNDARIES: &str = " \t'\"│`|:;,()[]{}<>$";

impl Term {
    /// Whether the terminal wrapped `line` onto the next.
    pub fn wraps(&self, line: Line) -> bool {
        self.grid()[line][self.last_column()].flags.contains(Flags::WRAPLINE)
    }

    /// The cell after `point`, also across lines.
    pub fn after(&self, point: Point) -> Option<Point> {
        if point.column < self.last_column() {
            return Some(Point::new(point.line, point.column + 1));
        }
        (point.line < self.bottommost_line()).then(|| Point::new(point.line + 1, Column(0)))
    }

    pub fn before(&self, point: Point) -> Option<Point> {
        if point.column > 0 {
            return Some(Point::new(point.line, point.column - 1));
        }
        (point.line > self.topmost_line()).then(|| Point::new(point.line - 1, self.last_column()))
    }

    /// The character shown at `point`, which for the second cell of a wide character is that
    /// character. `None` after the end of the line's text.
    fn written(&self, point: Point) -> Option<char> {
        let row = &self.grid()[point.line];
        if point.column >= row.line_length() {
            return None;
        }
        let flags = row[point.column].flags;
        if flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
            return self.after(point).and_then(|next| self.written(next));
        }
        let column =
            if flags.contains(Flags::WIDE_CHAR_SPACER) { point.column.saturating_sub(1) } else { point.column.0 };
        Some(row[Column(column)].c)
    }

    fn has_text(&self, point: Point) -> bool {
        self.written(point).is_some_and(|c| c != ' ')
    }

    /// The word at `point`, or the run of characters between two words. `None` where nothing was
    /// written.
    pub fn word_at(&self, point: Point) -> Option<Selection> {
        let separates = |c| WORD_BOUNDARIES.contains(c);
        let kind = separates(self.written(point)?);
        let same = |point: &Point| self.written(*point).is_some_and(|c| separates(c) == kind);

        let (mut start, mut end) = (point, point);
        while let Some(previous) =
            self.before(start).filter(|p| p.line == start.line || self.wraps(p.line)).filter(same)
        {
            start = previous;
        }
        while let Some(next) = self.after(end).filter(|p| p.line == end.line || self.wraps(end.line)).filter(same) {
            end = next;
        }
        Some(Selection::new(start, end))
    }

    /// The first word from `from` on, in the direction of `to` and not beyond it.
    pub fn word_toward(&self, from: Point, to: Point) -> Option<Selection> {
        let mut at = from;
        loop {
            if let Some(word) = self.word_at(at) {
                return Some(word);
            }
            if at == to {
                return None;
            }
            at = if from < to { self.after(at)? } else { self.before(at)? };
        }
    }

    pub fn line_start(&self, mut line: Line) -> Line {
        while line > self.topmost_line() && self.wraps(line - 1) {
            line -= 1;
        }
        line
    }

    pub fn line_end(&self, mut line: Line) -> Line {
        while line < self.bottommost_line() && self.wraps(line) {
            line += 1;
        }
        line
    }

    /// The line at `line` with the rows it wraps over, without the blanks around its text. `None`
    /// if it is blank.
    pub fn text_line(&self, line: Line) -> Option<Selection> {
        self.trimmed(self.whole_line(line))
    }

    pub fn whole_line(&self, line: Line) -> Selection {
        let start = Point::new(self.line_start(line), Column(0));
        Selection::new(start, Point::new(self.line_end(line), self.last_column()))
    }

    /// All the text of the screen and its history. `None` if there is none.
    pub fn all_text(&self) -> Option<Selection> {
        let start = Point::new(self.topmost_line(), Column(0));
        self.trimmed(Selection::new(start, Point::new(self.bottommost_line(), self.last_column())))
    }

    fn trimmed(&self, selection: Selection) -> Option<Selection> {
        let (start, end) = selection.ordered();
        let first = std::iter::successors(Some(start), |p| self.after(*p))
            .take_while(|p| *p <= end)
            .find(|p| self.has_text(*p))?;
        let last = std::iter::successors(Some(end), |p| self.before(*p))
            .take_while(|p| *p >= first)
            .find(|p| self.has_text(*p))?;
        Some(Selection::new(first, last))
    }

    /// The next cell with text after `point`.
    pub fn text_after(&self, point: Point) -> Option<Point> {
        std::iter::successors(self.after(point), |p| self.after(*p)).find(|p| self.has_text(*p))
    }

    pub fn text_before(&self, point: Point) -> Option<Point> {
        std::iter::successors(self.before(point), |p| self.before(*p)).find(|p| self.has_text(*p))
    }

    pub fn line_has_text(&self, line: Line) -> bool {
        self.grid()[line].line_length() > 0
    }

    /// The last line with text, or the first line if there is none.
    pub fn last_text_line(&self) -> Line {
        let lines = (self.topmost_line().0..=self.bottommost_line().0).rev().map(Line);
        lines.into_iter().find(|line| self.line_has_text(*line)).unwrap_or(self.topmost_line())
    }

    /// The text from `start` to `end`, with wrapped lines joined and without trailing blanks.
    pub fn text_between(&self, start: Point, end: Point) -> String {
        let mut text = String::new();
        for line in (start.line.0..=end.line.0).map(Line) {
            let row = &self.grid()[line];
            let mut from = if line == start.line { start.column } else { Column(0) };
            if from > 0 && row[from].flags.contains(Flags::WIDE_CHAR_SPACER) {
                from -= 1;
            }
            let to = if line == end.line { end.column } else { self.last_column() };
            for cell in &row[from..to + 1] {
                cell.push_text(&mut text);
            }
            if !self.wraps(line) {
                text.truncate(text.trim_end_matches(' ').len());
                text.push('\n');
            }
        }
        text.truncate(text.trim_end_matches([' ', '\n']).len());
        text
    }
}
