//! The selected cells of a screen.

use std::ops::Range;

use crate::grid::{Dimensions, Grid};
use crate::index::{Column, Line, Point};
use crate::term::cell::Cell;

/// The cells from `anchor`, where a selection started, to `head`, which moves. Both are selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Point,
    pub head: Point,
}

impl Selection {
    pub fn new(anchor: Point, head: Point) -> Self {
        Self { anchor, head }
    }

    /// The first and the last selected cell.
    pub fn ordered(self) -> (Point, Point) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    /// The first and the last selected cell that the history still holds.
    pub fn in_history(self, grid: &Grid<Cell>) -> Option<(Point, Point)> {
        let (start, end) = self.ordered();
        let top = grid.topmost_line();
        if end.line < top {
            return None;
        }
        Some((if start.line < top { Point::new(top, Column(0)) } else { start }, end))
    }

    /// Follows the text when `region` moves up by `delta` lines, or down when it is negative.
    /// Returns `None` once the text left the region.
    pub fn rotate(mut self, region: &Range<Line>, delta: i32, last_column: Column) -> Option<Self> {
        let backwards = self.anchor > self.head;
        let (start, end) =
            if backwards { (&mut self.head, &mut self.anchor) } else { (&mut self.anchor, &mut self.head) };
        // What scrolls off the top of the screen goes to the history, and stays selected.
        let to_history = region.start == 0;
        let moves = |point: &Point| (to_history || point.line >= region.start) && point.line < region.end;

        if moves(start) {
            start.line -= delta;
            if start.line >= region.end && end.line < region.end {
                return None;
            }
            if start.line < region.start && !to_history {
                *start = Point::new(region.start, Column(0));
            }
        }
        if moves(end) {
            end.line -= delta;
            if end.line < start.line {
                return None;
            }
            if end.line >= region.end {
                *end = Point::new(region.end - 1, last_column);
            }
        }
        Some(self)
    }
}
