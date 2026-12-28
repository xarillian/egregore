//! One terminal: fed with a program's output, read back as frames to draw, and asked to encode keys
//! and the mouse.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vte::ansi::{Processor, Timeout};

use crate::color::{Rgb, Theme};
use crate::gesture::{Gesture, Pointer, Select};
use crate::grid::{Dimensions, Scroll};
use crate::host::{CellSize, ClipboardWrites, SizeReporter};
use crate::index::{Column, Line, Point};
use crate::keys::{self, CursorKeys, KeyPress, LegacyModes, OtherKeys};
use crate::links::{LinkHit, LinkScan, Links};
use crate::mouse::{GridSize, MouseEvent, MouseReports};
use crate::screen::{Cell, Cursor, Screen, is_wide};
use crate::search::{Search, SearchProgress, SearchSpan, SearchStep};
use crate::selection::Selection;
use crate::term::cell::{Flags, LineLength};
use crate::term::{MIN_COLUMNS, Term, TermMode};

const SCROLLBACK_LINES: usize = 10_000;
/// The most rows that one call of [`Vt::text_rows`] returns.
const MAX_TEXT_ROWS: u64 = 128;
/// How long a program can keep its finished frame on screen while it draws the next.
const MAX_HOLD: Duration = Duration::from_secs(1);
/// What ends a bracketed paste.
const PASTE_END: &str = "\x1b[201~";

/// A cell of the screen or its history. Rows count from the top of the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellPosition {
    pub row: u32,
    pub col: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SelectionPositions {
    pub start: CellPosition,
    pub end: CellPosition,
}

pub struct TextRows {
    pub total: u64,
    pub rows: Vec<TextRow>,
}

pub struct TextRow {
    pub cells: Vec<TextCell>,
    pub wrapped: bool,
}

pub struct TextCell {
    pub text: String,
    pub wide: bool,
}

/// What a scrollbar shows, in rows: the history and the screen together, and the part in view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scrollbar {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
}

pub struct Frame {
    /// A row that didn't change since the last frame is the same `Rc`.
    pub rows: Vec<std::rc::Rc<Vec<Cell>>>,
    /// Every row changed (a resize, new colors): none is kept.
    pub all: bool,
    pub cursor: Option<Cursor>,
    /// The cursor's cell even when the program hides it (agents draw their
    /// own): where input methods put their candidate window.
    pub cursor_cell: Option<(u16, u16)>,
    pub bg: Rgb,
    pub alt_screen: bool,
    pub search_spans: Vec<SearchSpan>,
}

/// Turns off the parser's own support for synchronized updates, which buffers a program's output.
/// [`Term`] keeps the finished screen instead, so it answers queries during an update.
#[derive(Default)]
struct Unbuffered;

impl Timeout for Unbuffered {
    fn set_timeout(&mut self, _: Duration) {}

    fn clear_timeout(&mut self) {}

    fn pending_timeout(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy)]
struct Size {
    columns: usize,
    rows: usize,
}

impl Size {
    fn new(columns: u16, rows: u16) -> Self {
        Self { columns: usize::from(columns).max(MIN_COLUMNS), rows: usize::from(rows).max(1) }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

pub struct Vt {
    pub cols: u16,
    pub rows: u16,
    term: Term,
    parser: Processor<Unbuffered>,
    /// The start of a character whose other bytes are in the next read.
    unfinished: Vec<u8>,
    gesture: Gesture,
    mouse_reports: MouseReports,
    search: Option<Search>,
    search_progress: SearchProgress,
    search_spans: Vec<SearchSpan>,
    /// The last frame.
    drawn: Option<Screen>,
}

impl Vt {
    pub fn new(cols: u16, rows: u16, theme: &Theme) -> Self {
        Self {
            cols,
            rows,
            term: Term::new(SCROLLBACK_LINES, &Size::new(cols, rows), theme),
            parser: Processor::new(),
            unfinished: Vec::new(),
            gesture: Gesture::default(),
            mouse_reports: MouseReports::default(),
            search: None,
            search_progress: SearchProgress::default(),
            search_spans: Vec::new(),
            drawn: None,
        }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        // vte 0.15 drops the letter after a character that two reads share, so it only gets whole
        // characters.
        let joined;
        let bytes = if self.unfinished.is_empty() {
            bytes
        } else {
            joined = [&self.unfinished, bytes].concat();
            &joined
        };
        let (whole, unfinished) = bytes.split_at(bytes.len() - unfinished_character(bytes));
        self.parser.advance(&mut self.term, whole);
        self.unfinished = unfinished.to_vec();
        self.update_search();
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_width: u32, cell_height: u32) {
        if cols == 0 || rows == 0 {
            return;
        }
        (self.cols, self.rows) = (cols, rows);
        self.set_cell_size(cell_width, cell_height);
        self.term.resize(Size::new(cols, rows));
        self.term.report_size();
        self.update_search();
    }

    /// Changes the pixel size that later reports use. Reports nothing itself.
    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        self.term.host.cell_size = Some(CellSize { width: width.max(1), height: height.max(1) });
    }

    pub fn theme(&self) -> &Theme {
        self.term.colors.theme()
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.term.colors.set_theme(theme);
    }

    pub fn set_size_reporter(&mut self, reporter: SizeReporter) {
        self.term.host.size_reporter = reporter;
    }

    pub fn set_clipboard_writes(&mut self, writes: ClipboardWrites) {
        self.term.host.clipboard_writes = writes;
    }

    /// What the terminal answers the program since the last call.
    pub fn take_replies(&mut self) -> Vec<u8> {
        self.term.host.take_replies()
    }

    /// The text the program stored since the last call, in the clipboard and the primary selection.
    pub fn take_clipboard(&mut self) -> [Option<String>; 2] {
        self.term.host.take_clipboard()
    }

    /// The title, if the program set it since the last call.
    pub fn take_title(&mut self) -> Option<String> {
        std::mem::take(&mut self.term.host.title_changed).then(|| self.term.title().unwrap_or_default().to_owned())
    }

    pub fn alt_screen(&self) -> bool {
        self.term.is_alt_screen()
    }

    pub fn rendered_alt_screen(&self) -> bool {
        self.drawn.as_ref().is_some_and(|drawn| drawn.alt_screen)
    }

    pub fn might_render_alt(&self) -> bool {
        self.rendered_alt_screen()
            || self.alt_screen()
            || self.term.held.as_ref().is_some_and(|held| held.screen.alt_screen)
    }
}

/// The number of bytes at the end of `bytes` that start a UTF-8 character and do not finish it.
fn unfinished_character(bytes: &[u8]) -> usize {
    let starts_one = |tail: &[u8]| {
        std::str::from_utf8(tail).is_err_and(|error| error.valid_up_to() == 0 && error.error_len().is_none())
    };
    (1..=bytes.len().min(3)).find(|length| starts_one(&bytes[bytes.len() - length..])).unwrap_or(0)
}

/// Drawing.
impl Vt {
    /// Whether output since the last frame changed what's on screen: a title,
    /// or a cursor parked where it was, needs no frame.
    pub fn shows_change(&mut self) -> bool {
        if self.term.held.is_some() {
            return true;
        }
        let screen = Screen::capture(&mut self.term);
        !self.drawn.as_ref().is_some_and(|drawn| drawn.shows_same(&screen))
    }

    /// When a frame has to be drawn although the program still holds it.
    pub fn render_hold_deadline(&self) -> Option<Instant> {
        self.term.held.as_ref().map(|held| held.since + MAX_HOLD)
    }

    /// The screen to draw now: the current one, or the one a synchronized update holds.
    pub fn frame(&mut self) -> Frame {
        self.term.held = self.term.held.take().filter(|held| held.since.elapsed() < MAX_HOLD);
        let screen = match &self.term.held {
            Some(held) => held.screen.clone(),
            None => Screen::capture(&mut self.term),
        };
        let all =
            self.drawn.as_ref().is_none_or(|drawn| drawn.look != screen.look || drawn.rows.len() != screen.rows.len());
        self.drawn = Some(screen.clone());
        Frame {
            rows: screen.rows,
            all,
            cursor: screen.cursor,
            cursor_cell: screen.cursor_cell,
            bg: screen.bg,
            alt_screen: screen.alt_screen,
            search_spans: self.search_spans.clone(),
        }
    }
}

/// Scrolling.
impl Vt {
    /// Scrolls down by `delta` rows, or up when it is negative.
    pub fn scroll_viewport(&mut self, delta: isize) {
        let up = i32::try_from(delta.saturating_neg()).unwrap_or(if delta < 0 { i32::MAX } else { i32::MIN });
        self.scroll(Scroll::Delta(up));
    }

    /// Scrolls so `row` (from the scrollback's top) is the first visible row.
    pub fn scroll_to_row(&mut self, row: usize) {
        let offset = self.term.grid().display_offset();
        let target = self.term.history_size().saturating_sub(row);
        if let (Ok(offset), Ok(target)) = (i32::try_from(offset), i32::try_from(target)) {
            self.scroll(Scroll::Delta(target - offset));
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll(Scroll::Bottom);
    }

    pub fn scroll_to_top(&mut self) {
        self.scroll(Scroll::Top);
    }

    fn scroll(&mut self, scroll: Scroll) {
        self.term.scroll_display(scroll);
        self.update_search_spans();
    }

    pub fn scrollbar(&self) -> Scrollbar {
        let offset = self.term.history_size() - self.term.grid().display_offset();
        Scrollbar { total: self.term.total_lines() as u64, offset: offset as u64, len: self.term.screen_lines() as u64 }
    }

    /// Scrolls no further than it takes to show `row`.
    fn reveal(&mut self, row: u32) {
        let bar = self.scrollbar();
        let row = u64::from(row);
        let first = if row < bar.offset {
            row
        } else if row >= bar.offset + bar.len {
            row + 1 - bar.len
        } else {
            return;
        };
        self.scroll_to_row(usize::try_from(first).unwrap_or(usize::MAX));
    }
}

/// Selecting.
impl Vt {
    /// Feeds one mouse step of a selection: the cell under the pointer, and its pixels from the
    /// grid's corner. A plain click clears the selection.
    pub fn select(&mut self, step: Select, (col, row): (u16, u16), (x, y): (f32, f32), cell_width: f32) {
        let pointer = Pointer::new(self.viewport_point(col, row), (x, y), cell_width, self.cols);
        match step {
            Select::Press => self.gesture.press(&mut self.term, pointer, Instant::now()),
            Select::Drag => self.gesture.drag(&mut self.term, pointer),
            Select::Release => {}
        }
    }

    pub fn reset_selection_gesture(&mut self) {
        self.gesture.reset(&mut self.term);
    }

    pub fn cursor_position(&self) -> CellPosition {
        self.position(self.term.grid().cursor.point)
    }

    pub fn selection_positions(&self) -> Option<SelectionPositions> {
        let selection = self.term.selection?;
        let (start, end) = selection.in_history(self.term.grid())?;
        let (start, end) = if selection.anchor <= selection.head { (start, end) } else { (end, start) };
        Some(SelectionPositions { start: self.position(start), end: self.position(end) })
    }

    pub fn select_at(&mut self, at: Option<CellPosition>, to: Option<CellPosition>, mode: &str) -> Result<(), String> {
        if !matches!(mode, "cell" | "word" | "line") {
            return Err("terminal.select mode is cell, word or line".into());
        }
        let start = match at {
            Some(at) => self.point(at).ok_or("terminal.select at is outside the screen and history")?,
            None => self.term.grid().cursor.point,
        };
        let Some(to) = to else {
            self.term.selection = match mode {
                "word" => self.term.word_at(start),
                "line" => self.term.text_line(start.line),
                _ => Some(Selection::new(start, start)),
            };
            return Ok(());
        };
        let end = self.point(to).ok_or("terminal.select to is outside the screen and history")?;
        let mut selection = Selection::new(start, end);
        if mode == "line" {
            let edges = (Column(0), self.term.last_column());
            (selection.anchor.column, selection.head.column) =
                if start.line <= end.line { edges } else { (edges.1, edges.0) };
        }
        self.term.selection = Some(selection);
        self.reveal(to.row);
        Ok(())
    }

    /// Moves the selection's end to a viewport cell, keeping its start (Shift+click).
    /// Returns false when there is no selection to extend.
    pub fn extend_selection(&mut self, col: u16, row: u16) -> bool {
        let head = self.viewport_point(col, row);
        let Some(selection) = &mut self.term.selection else { return false };
        selection.head = head;
        true
    }

    pub fn adjust_selection(&mut self, direction: &str) -> Result<(), String> {
        let term = &self.term;
        let selection = term.selection.ok_or("terminal.adjust_selection needs a selection");
        let head = selection.map(|selection| selection.head);
        let page = term.screen_lines();
        let home = Point::new(term.topmost_line(), Column(0));
        let start_of = |head: Point| Point::new(head.line, Column(0));
        let end_of = |line: Line| Point::new(line, term.last_column());
        let lines_down = |head: Point| (head.line.0 + 1..=term.bottommost_line().0).map(Line);
        let head = match direction {
            "left" => head.map(|head| term.text_before(head).unwrap_or(head)),
            "right" => head.map(|head| term.text_after(head).unwrap_or(head)),
            "up" => head.map(|head| if head.line > home.line { Point::new(head.line - 1, head.column) } else { start_of(head) }),
            "down" => head.map(|head| {
                lines_down(head).find(|line| term.line_has_text(*line)).map_or(end_of(head.line), |line| Point::new(line, head.column))
            }),
            "page_up" => head.map(|head| if head.line - page >= home.line { Point::new(head.line - page, head.column) } else { home }),
            "page_down" => head.map(|head| {
                if head.line + page <= term.bottommost_line() { Point::new(head.line + page, head.column) } else { end_of(term.last_text_line()) }
            }),
            "home" => head.map(|_| home),
            "end" => head.map(|_| end_of(term.last_text_line())),
            "line_start" => head.map(start_of),
            "line_end" => head.map(|head| end_of(head.line)),
            _ => return Err("terminal.adjust_selection direction is left, right, up, down, page_up, page_down, home, end, line_start or line_end".into()),
        }?;
        let row = term.history_row(head.line);
        if let Some(selection) = &mut self.term.selection {
            selection.head = head;
        }
        self.reveal(row);
        Ok(())
    }

    /// Selects all the text on the screen and in its history.
    pub fn select_all(&mut self) {
        self.term.selection = self.term.all_text();
    }

    /// The selected text, if anything is selected.
    pub fn selection_text(&self) -> Option<String> {
        let (start, end) = self.term.selection?.in_history(self.term.grid())?;
        Some(self.term.text_between(start, end)).filter(|text| !text.is_empty())
    }

    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    /// The cell at `position`, if the screen or its history has it.
    fn point(&self, position: CellPosition) -> Option<Point> {
        let column = Column(usize::from(position.col));
        (column <= self.term.last_column()).then_some(())?;
        Some(Point::new(self.term.line_at_history_row(position.row)?, column))
    }

    fn position(&self, point: Point) -> CellPosition {
        CellPosition { row: self.term.history_row(point.line), col: u16::try_from(point.column.0).unwrap_or(u16::MAX) }
    }

    /// The cell at a place in the viewport, or the one closest to it.
    fn viewport_point(&self, col: u16, row: u16) -> Point {
        let row = usize::from(row).min(self.term.screen_lines() - 1);
        let column = Column(usize::from(col)).min(self.term.last_column());
        Point::new(self.term.viewport_top() + row, column)
    }
}

/// Reading text.
impl Vt {
    /// The text and width of the cells of viewport row `row`, as the screen holds
    /// them now (not as last painted): enough to find where right-to-left text
    /// shows. A wide character's tail cell is empty.
    pub fn viewport_row(&self, row: u16) -> Option<Vec<Cell>> {
        (usize::from(row) < self.term.screen_lines()).then_some(())?;
        let line = self.term.viewport_top() + usize::from(row);
        let hidden = |column: Column| self.term.grid()[line][column].flags.contains(Flags::HIDDEN);
        let cells = (0..self.term.columns()).map(Column).map(|column| Cell {
            text: if hidden(column) { String::new() } else { self.cell_text(line, column) },
            wide: is_wide(&self.term.grid()[line], column),
            ..Cell::default()
        });
        Some(cells.collect())
    }

    pub fn text_rows(&self, from: u64, count: u64) -> TextRows {
        let total = self.scrollbar().total;
        let end = total.min(from.saturating_add(count.min(MAX_TEXT_ROWS)));
        let lines = (from..end).map_while(|row| self.term.line_at_history_row(u32::try_from(row).ok()?));
        TextRows { total, rows: lines.map(|line| self.text_row(line)).collect() }
    }

    fn text_row(&self, line: Line) -> TextRow {
        let row = &self.term.grid()[line];
        let spacer = Flags::WIDE_CHAR_SPACER.union(Flags::LEADING_WIDE_CHAR_SPACER);
        let columns = (0..row.len()).map(Column).filter(|column| !row[*column].flags.intersects(spacer));
        let cells = columns.map(|column| TextCell { text: self.cell_text(line, column), wide: is_wide(row, column) });
        TextRow { cells: cells.collect(), wrapped: self.term.wraps(line) }
    }

    /// The text of a cell. Empty after the end of the line.
    fn cell_text(&self, line: Line, column: Column) -> String {
        let row = &self.term.grid()[line];
        let mut text = String::new();
        if column < row.line_length() {
            row[column].push_text(&mut text);
        }
        text
    }

    /// The link at a viewport cell. See [`Links::find`].
    pub fn link_at(
        &self,
        col: u16,
        row: u16,
        find: impl FnMut(&str, usize, LinkScan) -> Option<std::ops::Range<usize>>,
    ) -> Option<LinkHit> {
        Links { term: &self.term }.find(col, row, find)
    }
}

/// Searching.
impl Vt {
    /// Opens the search and looks for `needle`.
    pub fn start_search(&mut self, needle: &str) {
        self.search.get_or_insert_default();
        self.set_search_needle(needle);
    }

    pub fn set_search_needle(&mut self, needle: &str) {
        let Some(search) = &mut self.search else { return };
        search.set_needle(needle, &self.term);
        self.update_search_spans();
        self.progress_search();
    }

    pub fn clear_search(&mut self) {
        self.set_search_needle("");
    }

    /// The matches in view.
    pub fn search_spans(&self) -> &[SearchSpan] {
        &self.search_spans
    }

    pub fn search_progress(&self) -> SearchProgress {
        self.search_progress
    }

    /// Searches the next part of the history. Returns whether that changed anything.
    pub fn progress_search(&mut self) -> bool {
        let Some(search) = &mut self.search else { return false };
        search.step(&self.term);
        let before = (self.search_progress, std::mem::take(&mut self.search_spans));
        self.update_search_spans();
        before.0 != self.search_progress || before.1 != self.search_spans
    }

    /// Selects another match and scrolls to it. Returns false until the whole history is searched,
    /// because the matches have no numbers before that.
    pub fn search_navigate(&mut self, step: SearchStep) -> bool {
        let Some(search) = self.search.as_mut().filter(|_| self.search_progress.complete) else { return false };
        let Some(row) = search.select(step, &self.term).and_then(|row| u32::try_from(row).ok()) else { return false };
        self.reveal(row);
        self.update_search_spans();
        true
    }

    fn update_search(&mut self) {
        if let Some(search) = &mut self.search {
            search.update(&self.term);
            self.update_search_spans();
        }
    }

    fn update_search_spans(&mut self) {
        if let Some(search) = &self.search {
            self.search_progress = search.progress(&self.term);
            self.search_spans = search.spans(&self.term);
        }
    }
}

/// Input.
impl Vt {
    pub fn kitty_keyboard_flags(&self) -> u8 {
        self.term.keyboard_modes().bits()
    }

    /// Whether the program wants keys as Windows' key events (mode 9001).
    pub fn win32_input(&self) -> bool {
        self.term.mode().contains(TermMode::WIN32_INPUT)
    }

    pub fn mouse_tracking(&self) -> bool {
        self.term.mouse.tracking.is_some()
    }

    /// Wraps pasted text the way the program asked (bracketed paste or not).
    pub fn paste_bytes(&self, text: &str) -> Vec<u8> {
        if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            let mut clean = String::with_capacity(text.len());
            for character in text.chars() {
                clean.push(character);
                // Check after each character: the text around a removed marker can join into another.
                if clean.ends_with(PASTE_END) {
                    clean.truncate(clean.len() - PASTE_END.len());
                }
            }
            [b"\x1b[200~".as_slice(), clean.as_bytes(), PASTE_END.as_bytes()].concat()
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
        }
    }

    /// Encodes a key press for the keyboard modes the program chose.
    pub fn encode_key(&self, press: &KeyPress) -> Vec<u8> {
        let mode = self.term.mode();
        let legacy = LegacyModes {
            cursor_keys: if mode.contains(TermMode::APP_CURSOR) { CursorKeys::Application } else { CursorKeys::Normal },
            other_keys: if mode.contains(TermMode::MODIFY_OTHER_KEYS) {
                OtherKeys::WithModifiers
            } else {
                OtherKeys::Plain
            },
        };
        keys::encode(press, self.term.keyboard_modes(), legacy).into_bytes()
    }

    /// Encodes a mouse event for the tracking mode the program chose. Empty if it wants none.
    pub fn encode_mouse(&mut self, event: MouseEvent, (cell_width, cell_height): (f32, f32)) -> Vec<u8> {
        let size = GridSize { columns: self.cols, rows: self.rows, cell_width, cell_height };
        self.mouse_reports.encode(event, self.term.mouse, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_that_never_ends_its_update_loses_the_hold_at_the_deadline() {
        let theme = Theme {
            fg: Rgb(255, 255, 255),
            bg: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            selection_bg: Rgb(0, 0, 255),
            palette16: [Rgb(0, 0, 0); 16],
            minimum_contrast: 1.0,
        };
        let mut vt = Vt::new(20, 3, &theme);
        vt.write(b"before\x1b[?2026h\r\x1b[Kafter");
        let held = vt.frame();
        let overdue = Instant::now() - MAX_HOLD;

        if let Some(held) = &mut vt.term.held {
            held.since = overdue;
        }
        let released = vt.frame();

        assert_eq!(held.rows[0][0].text, "b");
        assert_eq!(released.rows[0][0].text, "a");
        assert_eq!(vt.render_hold_deadline(), None);
    }
}
