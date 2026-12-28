//! Selecting with the mouse: a drag selects cells, a double click words, a triple click lines.

use std::time::{Duration, Instant};

use crate::index::Point;
use crate::selection::Selection;
use crate::term::Term;

const REPEAT_INTERVAL: Duration = Duration::from_millis(500);
/// How far apart, in pixels, two clicks may be and still count as a double click.
const REPEAT_DISTANCE: f32 = 4.0;
/// How far across a cell a drag has to be to take it. Ghostty chose 60% because it felt good.
const CELL_THRESHOLD: f32 = 0.6;

#[derive(Clone, Copy, Debug)]
pub enum Select {
    Press,
    Drag,
    Release,
}

/// Where the pointer is: the cell under it, and its position in pixels from the grid's corner.
#[derive(Clone, Copy, Debug)]
pub struct Pointer {
    cell: Point,
    x: f32,
    y: f32,
    side: Side,
}

impl Pointer {
    pub fn new(cell: Point, (x, y): (f32, f32), cell_width: f32, columns: u16) -> Self {
        // Ghostty compares whole pixels.
        let threshold = (cell_width * CELL_THRESHOLD).round();
        let column = (x / cell_width.max(1.0)).floor().clamp(0.0, f32::from(columns.saturating_sub(1)));
        let across = x - column * cell_width;
        Self { cell, x, y, side: if across < threshold { Side::Left } else { Side::Right } }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug)]
enum Unit {
    Cell,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug)]
struct Click {
    pointer: Pointer,
    at: Instant,
    unit: Unit,
}

/// One press of the mouse button, until the next one.
#[derive(Default)]
pub struct Gesture {
    click: Option<Click>,
}

impl Gesture {
    pub fn press(&mut self, term: &mut Term, pointer: Pointer, now: Instant) {
        let repeats = self.click.filter(|click| {
            now.duration_since(click.at) <= REPEAT_INTERVAL
                && (pointer.x - click.pointer.x).hypot(pointer.y - click.pointer.y) <= REPEAT_DISTANCE
        });
        let unit = match (repeats, term.pressed) {
            (Some(Click { unit: Unit::Cell, .. }), Some(_)) => Unit::Word,
            (Some(_), Some(_)) => Unit::Line,
            _ => Unit::Cell,
        };
        term.pressed = Some(Selection::new(pointer.cell, pointer.cell));
        term.selection = match unit {
            Unit::Cell => None,
            Unit::Word => term.word_at(pointer.cell),
            Unit::Line => term.text_line(pointer.cell.line),
        };
        self.click = Some(Click { pointer, at: now, unit });
    }

    pub fn drag(&mut self, term: &mut Term, pointer: Pointer) {
        // The pressed cell is gone if the program switched screens, or its line left the history.
        let Some((click, pressed)) = self.click.zip(term.pressed) else { return };
        let selection = match click.unit {
            Unit::Cell => drag_cells(term, (pressed.anchor, click.pointer.side), (pointer.cell, pointer.side)),
            Unit::Word => drag_words(term, pressed.anchor, pointer.cell),
            Unit::Line => drag_lines(term, pressed.anchor, pointer.cell),
        };
        if let Some(selection) = selection {
            term.selection = Some(selection);
        }
    }

    pub fn reset(&mut self, term: &mut Term) {
        self.click = None;
        term.pressed = None;
    }
}

/// The cells whose threshold lies between the press and the pointer.
fn drag_cells(term: &Term, pressed: (Point, Side), dragged: (Point, Side)) -> Option<Selection> {
    let (start, end) = if pressed <= dragged { (pressed, dragged) } else { (dragged, pressed) };

    let first = if start.1 == Side::Left { start.0 } else { term.after(start.0)? };
    let last = if end.1 == Side::Right { end.0 } else { term.before(end.0)? };
    if first > last {
        return None;
    }
    Some(if pressed <= dragged { Selection::new(first, last) } else { Selection::new(last, first) })
}

fn drag_words(term: &Term, pressed: Point, dragged: Point) -> Option<Selection> {
    let (first, last) = term.word_toward(pressed, dragged)?.ordered();
    let (start, end) = term.word_toward(dragged, pressed)?.ordered();
    Some(if dragged < pressed { Selection::new(start, last) } else { Selection::new(first, end) })
}

fn drag_lines(term: &Term, pressed: Point, dragged: Point) -> Option<Selection> {
    let (start, end) = term.text_line(dragged.line)?.ordered();
    let (first, last) = term.text_line(pressed.line).unwrap_or_else(|| term.whole_line(pressed.line)).ordered();
    Some(if dragged < pressed { Selection::new(start, last) } else { Selection::new(first, end) })
}
