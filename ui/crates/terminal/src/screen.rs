//! A screen as it is drawn: cells with their colors resolved.

use std::collections::HashMap;
use std::rc::Rc;

use vte::ansi::CursorShape as VteCursorShape;

use crate::color::{Rgb, is_graphic, readable};
use crate::grid::{Dimensions, Row};
use crate::index::{Column, Line, Point};
use crate::term::Term;
use crate::term::cell::{Cell as GridCell, Flags, LineLength};
use crate::term::color::Colors;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    /// Empty after the end of a line, and for the second half of a wide character.
    pub text: String,
    pub fg: Rgb,
    pub bg: Option<Rgb>,
    pub selection_bg: Option<Rgb>,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub underline: Option<Underline>,
    /// The underline's own color (SGR 58); `None` draws it in the text's color.
    pub underline_color: Option<Rgb>,
    pub strike: bool,
    pub wide: bool,
}

impl Cell {
    pub fn painted_bg(&self) -> Option<Rgb> {
        self.selection_bg.or(self.bg)
    }
}

/// How a cell is underlined (SGR 4, 4:1 to 4:5, 21).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Underline {
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Bar,
    Underline,
    Hollow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub x: u16,
    pub y: u16,
    pub shape: CursorShape,
    pub color: Rgb,
}

/// The first and the last selected column of a row.
type SelectedColumns = Option<(u16, u16)>;

/// What every row was read with. When it changes, no row is as it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    columns: usize,
    colors: u64,
}

/// The rows as they were last read, so a row nothing wrote to is not read again.
#[derive(Default)]
pub struct ReadRows {
    look: Look,
    rows: HashMap<u64, (Rc<Vec<Cell>>, SelectedColumns)>,
    /// How many rows were read. Numbers them.
    count: u64,
}

/// What the viewport shows at one moment.
#[derive(Clone)]
pub struct Screen {
    /// A row that didn't change since the last screen is the same `Rc`.
    pub rows: Vec<Rc<Vec<Cell>>>,
    pub cursor: Option<Cursor>,
    pub cursor_cell: Option<(u16, u16)>,
    pub bg: Rgb,
    pub alt_screen: bool,
    pub look: Look,
}

impl Screen {
    pub fn capture(term: &mut Term) -> Self {
        let look = Look { columns: term.columns(), colors: term.colors.revision() };
        let mut read = std::mem::take(&mut term.read_rows);
        let mut known = if read.look == look { read.rows } else { HashMap::new() };

        let top = term.viewport_top();
        let selection = term.selection.and_then(|selection| selection.in_history(term.grid()));
        read.rows = HashMap::with_capacity(term.screen_lines());
        read.look = look;
        let mut rows = Vec::with_capacity(term.screen_lines());
        for line in (top.0..).map(Line).take(term.screen_lines()) {
            let selected = selection.and_then(|range| selected_columns(range, line, &term.grid()[line]));
            let id = term.identify_row(line, &mut read.count);
            let row = match known.remove(&id) {
                Some((row, was_selected)) if was_selected == selected => row,
                _ => Rc::new(read_row(&term.grid()[line], &term.colors, selected)),
            };
            read.rows.insert(id, (row.clone(), selected));
            rows.push(row);
        }
        term.read_rows = read;

        let cursor_cell = cursor_cell(term);
        Self {
            cursor: cursor_cell.and_then(|(x, y)| {
                let tail = rows
                    .get(usize::from(y))
                    .zip(x.checked_sub(1))
                    .is_some_and(|(row, left)| row[usize::from(left)].wide);
                Some(Cursor {
                    x: if tail { x - 1 } else { x },
                    y,
                    shape: shape(term.cursor_shape())?,
                    color: term.colors.cursor(),
                })
            }),
            rows,
            cursor_cell,
            bg: term.colors.background(),
            alt_screen: term.is_alt_screen(),
            look,
        }
    }

    /// Whether the two look the same.
    pub fn shows_same(&self, other: &Self) -> bool {
        self.look == other.look
            && self.cursor == other.cursor
            && self.cursor_cell == other.cursor_cell
            && self.alt_screen == other.alt_screen
            && self.rows.len() == other.rows.len()
            && self.rows.iter().zip(&other.rows).all(|(a, b)| Rc::ptr_eq(a, b))
    }
}

/// The cursor's cell in the viewport, unless the viewport is scrolled away from it.
fn cursor_cell(term: &Term) -> Option<(u16, u16)> {
    let cursor = term.grid().cursor.point;
    let y = cursor.line - term.viewport_top();
    (y < term.screen_lines()).then_some(())?;
    Some((u16::try_from(cursor.column.0).ok()?, u16::try_from(y.0).ok()?))
}

fn shape(shape: VteCursorShape) -> Option<CursorShape> {
    Some(match shape {
        VteCursorShape::Block => CursorShape::Block,
        VteCursorShape::Underline => CursorShape::Underline,
        VteCursorShape::Beam => CursorShape::Bar,
        VteCursorShape::HollowBlock => CursorShape::Hollow,
        VteCursorShape::Hidden => return None,
    })
}

/// The columns of `line` between two cells. Takes a wide character whole.
fn selected_columns((start, end): (Point, Point), line: Line, row: &Row<GridCell>) -> SelectedColumns {
    if line < start.line || line > end.line {
        return None;
    }
    let mut first = if line == start.line { start.column } else { Column(0) };
    let mut last = if line == end.line { end.column } else { Column(row.len() - 1) };
    if first > 0 && row[first].flags.contains(Flags::WIDE_CHAR_SPACER) {
        first -= 1;
    }
    if last + 1 < row.len() && row[last].flags.contains(Flags::WIDE_CHAR) {
        last += 1;
    }
    Some((u16::try_from(first.0).ok()?, u16::try_from(last.0).ok()?))
}

fn read_row(row: &Row<GridCell>, colors: &Colors, selected: SelectedColumns) -> Vec<Cell> {
    let written = row.line_length();
    let is_selected = |x: u16| selected.is_some_and(|(first, last)| (first..=last).contains(&x));
    (0..row.len())
        .map(Column)
        .zip(0..)
        .map(|(column, x)| Cell {
            wide: is_wide(row, column),
            ..read_cell(
                &row[column],
                colors,
                if column < written { Blank::Space } else { Blank::Empty },
                is_selected(x),
            )
        })
        .collect()
}

/// Whether the character at `column` has two cells. Erasing one of them leaves half a character.
pub fn is_wide(row: &Row<GridCell>, column: Column) -> bool {
    row[column].flags.contains(Flags::WIDE_CHAR)
        && column + 1 < row.len()
        && row[column + 1].flags.contains(Flags::WIDE_CHAR_SPACER)
}

/// The text of a blank cell: a space between two words, or nothing after the last.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Blank {
    Space,
    Empty,
}

fn read_cell(cell: &GridCell, colors: &Colors, blank: Blank, selected: bool) -> Cell {
    let flags = cell.flags;
    let mut fg = colors.resolve(cell.fg).unwrap_or_else(|| colors.foreground());
    let mut bg = colors.resolve(cell.bg);
    if flags.contains(Flags::INVERSE) {
        (fg, bg) = (bg.unwrap_or_else(|| colors.background()), Some(fg));
    }

    let mut text = String::new();
    if blank == Blank::Space && !flags.contains(Flags::HIDDEN) {
        cell.push_text(&mut text);
    }

    let theme = colors.theme();
    let selection_bg = selected.then_some(theme.selection_bg);
    // Contrast adjustment is opt-in; graphics always keep their colors.
    if theme.minimum_contrast > 1.0 && !is_graphic(&text) {
        fg = readable(fg, selection_bg.or(bg).unwrap_or_else(|| colors.background()), theme.minimum_contrast);
    }

    let underline = underline(flags);
    Cell {
        text,
        fg,
        bg,
        selection_bg,
        bold: flags.contains(Flags::BOLD),
        italic: flags.contains(Flags::ITALIC),
        faint: flags.contains(Flags::DIM),
        underline,
        // Reverse video swaps the text's colors, not the underline's own.
        underline_color: underline.and(cell.underline_color()).and_then(|color| colors.resolve(color)),
        strike: flags.contains(Flags::STRIKEOUT),
        wide: false,
    }
}

fn underline(flags: Flags) -> Option<Underline> {
    [
        (Flags::UNDERLINE, Underline::Single),
        (Flags::DOUBLE_UNDERLINE, Underline::Double),
        (Flags::UNDERCURL, Underline::Curly),
        (Flags::DOTTED_UNDERLINE, Underline::Dotted),
        (Flags::DASHED_UNDERLINE, Underline::Dashed),
    ]
    .into_iter()
    .find_map(|(flag, underline)| flags.contains(flag).then_some(underline))
}
