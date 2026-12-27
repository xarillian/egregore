//! The state a program's output drives: two screens, the modes, and the cursor.

use std::ops::{Index, IndexMut, Range};
use std::time::Instant;
use std::{cmp, mem};

use bitflags::bitflags;
use vte::ansi::{
    self, Attr, CharsetIndex, Color, CursorShape, CursorStyle, Handler, Hyperlink, KeyboardModes,
    KeyboardModesApplyBehavior, ModifyOtherKeys, NamedColor, NamedMode, PrivateMode, Rgb, StandardCharset,
};

use crate::cluster::{self, Joins};
use crate::color::Theme;
use crate::grid::{Dimensions, Grid, Scroll};
use crate::host::Host;
use crate::index::{self, Column, Line, Point};
use crate::mouse::{MouseFormat, MouseModes, MouseTracking};
use crate::screen::{ReadRows, Screen};
use crate::selection::Selection;
use crate::term::cell::{BLANK, Cell, Flags};
use crate::term::color::Colors;

mod bounds;
pub mod cell;
pub mod color;

/// A wide character needs two columns, so no terminal is narrower.
pub const MIN_COLUMNS: usize = 2;

/// The most titles, and the most keyboard modes, a program can have saved.
const STACK_MAX_DEPTH: usize = 4096;

/// Default tab interval, corresponding to terminfo `it` value.
const INITIAL_TABSTOPS: usize = 8;

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct TermMode: u16 {
        const SHOW_CURSOR        = 1;
        const APP_CURSOR         = 1 << 1;
        const BRACKETED_PASTE    = 1 << 2;
        const LINE_WRAP          = 1 << 3;
        const LINE_FEED_NEW_LINE = 1 << 4;
        const ORIGIN             = 1 << 5;
        const INSERT             = 1 << 6;
        const FOCUS_IN_OUT       = 1 << 7;
        const ALT_SCREEN         = 1 << 8;
        const ALTERNATE_SCROLL   = 1 << 9;
        const SIZE_REPORTS       = 1 << 10;
        const WIN32_INPUT        = 1 << 11;
        const MODIFY_OTHER_KEYS  = 1 << 12;
    }
}

impl TermMode {
    /// The flag behind a DEC private mode that does nothing but turn one on and off.
    fn of_private_mode(mode: u16) -> Option<Self> {
        Some(match mode {
            1 => Self::APP_CURSOR,
            6 => Self::ORIGIN,
            7 => Self::LINE_WRAP,
            25 => Self::SHOW_CURSOR,
            1004 => Self::FOCUS_IN_OUT,
            1007 => Self::ALTERNATE_SCROLL,
            2004 => Self::BRACKETED_PASTE,
            2048 => Self::SIZE_REPORTS,
            9001 => Self::WIN32_INPUT,
            _ => return None,
        })
    }
}

impl Default for TermMode {
    fn default() -> TermMode {
        TermMode::SHOW_CURSOR.union(TermMode::LINE_WRAP).union(TermMode::ALTERNATE_SCROLL)
    }
}

/// The Kitty keyboard modes of one screen. The last entry is the one in effect.
#[derive(Default)]
struct KeyboardStack(Vec<KeyboardModes>);

impl KeyboardStack {
    fn current(&self) -> KeyboardModes {
        self.0.last().copied().unwrap_or(KeyboardModes::NO_MODE)
    }

    fn push(&mut self, mode: KeyboardModes) {
        if self.0.len() >= STACK_MAX_DEPTH {
            self.0.remove(0);
        }
        self.0.push(mode);
    }

    fn pop(&mut self, count: usize) {
        self.0.truncate(self.0.len().saturating_sub(count));
    }

    fn apply(&mut self, mode: KeyboardModes, behavior: KeyboardModesApplyBehavior) {
        let current = self.current();
        let next = match behavior {
            KeyboardModesApplyBehavior::Replace => mode,
            KeyboardModesApplyBehavior::Union => current.union(mode),
            KeyboardModesApplyBehavior::Difference => current.difference(mode),
        };
        match self.0.last_mut() {
            Some(top) => *top = next,
            None => self.0.push(next),
        }
    }
}

/// The screen a program froze when it started a synchronized update (mode 2026).
pub struct Held {
    pub since: Instant,
    pub screen: Screen,
}

pub struct Term {
    pub selection: Option<Selection>,

    /// The cell where the mouse button went down, as a selection so it follows the text.
    pub pressed: Option<Selection>,

    /// What the last captured screen read. See [`Screen::capture`].
    pub read_rows: ReadRows,

    /// What the program sends to the terminal's owner, and what goes back.
    pub host: Host,

    pub colors: Colors,

    pub mouse: MouseModes,

    pub held: Option<Held>,

    /// Counts the times the rows were renumbered: a resize, a screen switch, or cleared history.
    pub epoch: u64,

    /// The screen buffer in use: the alternate one while `ALT_SCREEN` is on, otherwise the primary.
    grid: Grid<Cell>,

    /// The screen buffer not in use.
    inactive_grid: Grid<Cell>,

    /// Index into `charsets`, pointing to what ASCII is currently being mapped to.
    active_charset: CharsetIndex,

    tabs: TabStops,

    mode: TermMode,

    /// Scroll region.
    ///
    /// Range going from top to bottom of the terminal, indexed from the top of the viewport.
    scroll_region: Range<Line>,

    /// The cursor shape the program chose.
    cursor_shape: Option<CursorShape>,

    title: Option<String>,

    /// Stack of saved window titles. When a title is popped from this stack, the `title` for the
    /// term is set.
    title_stack: Vec<Option<String>>,

    keyboard: KeyboardStack,

    /// The keyboard modes of the screen buffer not in use.
    inactive_keyboard: KeyboardStack,

    /// The text of the cluster that the next character may join. Kept to reuse its allocation.
    cluster: String,
}

impl Term {
    pub fn new<D: Dimensions>(scrolling_history: usize, dimensions: &D, theme: &Theme) -> Term {
        let num_cols = dimensions.columns();
        let num_lines = dimensions.screen_lines();

        Term {
            selection: None,
            pressed: None,
            read_rows: ReadRows::default(),
            host: Host::default(),
            colors: Colors::new(theme),
            mouse: MouseModes::default(),
            held: None,
            epoch: 0,
            grid: Grid::new(num_lines, num_cols, scrolling_history),
            inactive_grid: Grid::new(num_lines, num_cols, 0),
            active_charset: CharsetIndex::default(),
            tabs: TabStops::new(num_cols),
            mode: TermMode::default(),
            scroll_region: Line(0)..Line(num_lines as i32),
            cursor_shape: None,
            title: None,
            title_stack: Vec::new(),
            keyboard: KeyboardStack::default(),
            inactive_keyboard: KeyboardStack::default(),
            cluster: String::new(),
        }
    }

    pub fn scroll_display(&mut self, scroll: Scroll) {
        self.grid.scroll_display(scroll);
    }

    pub fn grid(&self) -> &Grid<Cell> {
        &self.grid
    }

    pub fn is_alt_screen(&self) -> bool {
        self.mode.contains(TermMode::ALT_SCREEN)
    }

    /// The first line in view.
    pub fn viewport_top(&self) -> Line {
        Line(0) - self.grid.display_offset()
    }

    /// The number of `line` when counted from the top of the history.
    pub fn history_row(&self, line: Line) -> u32 {
        u32::try_from((line - self.topmost_line()).0).unwrap_or(0)
    }

    pub fn line_at_history_row(&self, row: u32) -> Option<Line> {
        let line = self.topmost_line() + i32::try_from(row).ok()?;
        (line <= self.bottommost_line()).then_some(line)
    }

    /// The number of the oldest line in the history, counted from the first line ever written.
    pub fn first_row(&self) -> u64 {
        self.grid.dropped_lines()
    }

    /// The number of `line`, counted from the first line ever written.
    pub fn row_number(&self, line: Line) -> u64 {
        self.first_row() + u64::from(self.history_row(line))
    }

    /// The line with a [`row_number`](Self::row_number). The screen or its history must have it.
    pub fn line_number(&self, row: u64) -> Line {
        self.topmost_line() + (row - self.first_row()) as usize
    }

    /// The number that stands for `line`'s content. A line gets a new one from `count` once
    /// something wrote to it.
    pub fn identify_row(&mut self, line: Line, count: &mut u64) -> u64 {
        self.grid.identify_row(line, count)
    }

    pub fn mode(&self) -> TermMode {
        self.mode
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn keyboard_modes(&self) -> KeyboardModes {
        self.keyboard.current()
    }

    pub fn cursor_shape(&self) -> CursorShape {
        if self.mode.contains(TermMode::SHOW_CURSOR) {
            self.cursor_shape.unwrap_or_default()
        } else {
            CursorShape::Hidden
        }
    }

    /// Resize terminal to new dimensions.
    pub fn resize<S: Dimensions>(&mut self, size: S) {
        let old_cols = self.columns();
        let old_lines = self.screen_lines();

        let num_cols = size.columns();
        let num_lines = size.screen_lines();

        if old_cols == num_cols && old_lines == num_lines {
            return;
        }

        // The held screen has the old size.
        self.held = None;

        // How far the lines move down, or up, to keep the cursor on the screen.
        let history_size = self.history_size();
        let mut delta = num_lines as i32 - old_lines as i32;
        let min_delta = cmp::min(0, num_lines as i32 - self.grid.cursor.point.line.0 - 1);
        delta = cmp::min(cmp::max(delta, min_delta), history_size as i32);

        let is_alt = self.mode.contains(TermMode::ALT_SCREEN);
        self.grid.resize(!is_alt, num_lines, num_cols);
        self.inactive_grid.resize(is_alt, num_lines, num_cols);

        // Invalidate selection and tabs only when necessary.
        if old_cols != num_cols {
            self.clear_selections();

            // Recreate tabs list.
            self.tabs.resize(num_cols);
        } else {
            let max_lines = cmp::max(num_lines, old_lines) as i32;
            self.rotate_selections(&(Line(0)..Line(max_lines)), -delta);
        }

        // Reset scrolling region.
        self.scroll_region = Line(0)..Line(self.screen_lines() as i32);
        self.epoch += 1;
    }

    fn rotate_selections(&mut self, region: &Range<Line>, delta: i32) {
        let last_column = self.last_column();
        for slot in [&mut self.selection, &mut self.pressed] {
            *slot = slot.take().and_then(|selection| selection.rotate(region, delta, last_column));
        }
    }

    fn clear_selections(&mut self) {
        self.selection = None;
        self.pressed = None;
    }

    /// Swap primary and alternate screen buffer.
    fn swap_alt(&mut self) {
        if !self.mode.contains(TermMode::ALT_SCREEN) {
            // Set alt screen cursor to the current primary screen cursor.
            self.inactive_grid.cursor = self.grid.cursor.clone();

            // Drop information about the primary screens saved cursor.
            self.grid.saved_cursor = self.grid.cursor.clone();

            // Reset alternate screen contents.
            self.inactive_grid.reset_region(..);
        }

        mem::swap(&mut self.keyboard, &mut self.inactive_keyboard);
        mem::swap(&mut self.grid, &mut self.inactive_grid);
        self.mode.toggle(TermMode::ALT_SCREEN);
        self.clear_selections();
        self.epoch += 1;
    }

    /// Scroll screen down.
    ///
    /// Text moves down; clear at bottom
    /// Expects origin to be in scroll range.
    fn scroll_down_relative(&mut self, origin: Line, mut lines: usize) {
        lines = cmp::min(lines, (self.scroll_region.end - self.scroll_region.start).0 as usize);
        lines = cmp::min(lines, (self.scroll_region.end - origin).0 as usize);

        let region = origin..self.scroll_region.end;

        self.rotate_selections(&region, -(lines as i32));

        // Scroll between origin and bottom
        self.grid.scroll_down(&region, lines);
    }

    /// Scroll screen up
    ///
    /// Text moves up; clear at top
    /// Expects origin to be in scroll range.
    fn scroll_up_relative(&mut self, origin: Line, mut lines: usize) {
        lines = cmp::min(lines, (self.scroll_region.end - self.scroll_region.start).0 as usize);

        let region = origin..self.scroll_region.end;

        self.rotate_selections(&region, lines as i32);

        self.grid.scroll_up(&region, lines);
    }

    fn deccolm(&mut self) {
        // Setting 132 column font makes no sense, but run the other side effects.
        // Clear scrolling region.
        self.set_scrolling_region(1, None);

        // Clear grid.
        self.grid.reset_region(..);
    }

    /// Freezes the screen until the program ends its synchronized update.
    fn hold(&mut self) {
        if self.held.is_none() {
            let screen = Screen::capture(self);
            self.held = Some(Held { since: Instant::now(), screen });
        }
    }

    /// Insert a linebreak at the current cursor position.
    fn wrapline(&mut self) {
        if !self.mode.contains(TermMode::LINE_WRAP) {
            return;
        }

        self.grid.cursor_cell().flags.insert(Flags::WRAPLINE);

        if self.grid.cursor.point.line + 1 >= self.scroll_region.end {
            self.linefeed();
        } else {
            self.grid.cursor.point.line += 1;
        }

        self.grid.cursor.point.column = Column(0);
        self.grid.cursor.input_needs_wrap = false;
    }

    /// Write `c` to the cell at the cursor position.
    #[inline(always)]
    fn write_at_cursor(&mut self, c: char) {
        let c = self.grid.cursor.charsets[self.active_charset].map(c);
        let fg = self.grid.cursor.template.fg;
        let bg = self.grid.cursor.template.bg;
        let flags = self.grid.cursor.template.flags;
        let extra = self.grid.cursor.template.extra.clone();

        let mut cursor_cell = self.grid.cursor_cell();

        // Clear all related cells when overwriting a fullwidth cell.
        if cursor_cell.flags.intersects(Flags::WIDE_CHAR.union(Flags::WIDE_CHAR_SPACER)) {
            // Remove wide char and spacer.
            let wide = cursor_cell.flags.contains(Flags::WIDE_CHAR);
            let point = self.grid.cursor.point;
            if wide && point.column < self.last_column() {
                self.grid[point.line][point.column + 1].flags.remove(Flags::WIDE_CHAR_SPACER);
            } else if point.column > 0 {
                self.grid[point.line][point.column - 1].clear_wide();
            }

            // Remove leading spacers.
            if point.column <= 1 && point.line != self.topmost_line() {
                let column = self.last_column();
                self.grid[point.line - 1i32][column].flags.remove(Flags::LEADING_WIDE_CHAR_SPACER);
            }

            cursor_cell = self.grid.cursor_cell();
        }

        cursor_cell.c = c;
        cursor_cell.fg = fg;
        cursor_cell.bg = bg;
        cursor_cell.flags = flags;
        cursor_cell.extra = extra;
    }

    /// Writes `c` with extra cell flags, such as those of a wide character or its spacer.
    fn write_flagged(&mut self, c: char, flags: Flags) {
        self.grid.cursor.template.flags.insert(flags);
        self.write_at_cursor(c);
        self.grid.cursor.template.flags.remove(flags);
    }

    /// Writes `c` over two cells and leaves the cursor on the second. The cursor must not be in the
    /// last column.
    fn write_wide(&mut self, c: char) {
        self.write_flagged(c, Flags::WIDE_CHAR);
        self.grid.cursor.point.column += 1;
        self.write_flagged(BLANK, Flags::WIDE_CHAR_SPACER);
    }

    /// Moves the cursor past the cell it just wrote, or marks the wrap that the next character makes.
    fn advance_cursor(&mut self) {
        if self.grid.cursor.point.column + 1 < self.columns() {
            self.grid.cursor.point.column += 1;
        } else {
            self.grid.cursor.input_needs_wrap = true;
        }
    }

    /// The cell holding the character before the cursor, unless the cursor is in the first column.
    fn previous_character(&self) -> Option<Point> {
        let Point { line, mut column } = self.grid.cursor.point;
        if !self.grid.cursor.input_needs_wrap {
            column = Column(column.0.checked_sub(1)?);
        }
        if self.grid[line][column].flags.contains(Flags::WIDE_CHAR_SPACER) {
            column = Column(column.0.checked_sub(1)?);
        }
        Some(Point::new(line, column))
    }

    /// Adds `c` to the cluster before the cursor. Returns whether it belonged there.
    fn join_cluster(&mut self, c: char) -> bool {
        let Some(point) = self.previous_character() else { return false };
        self.cluster.clear();
        self.grid[point].push_text(&mut self.cluster);

        match cluster::join(&mut self.cluster, c) {
            Joins::Not => return false,
            Joins::Ignored => {}
            Joins::Unchanged => self.grid[point].push_zerowidth(c),
            Joins::Wide => {
                if let Some(point) = self.widen(point) {
                    self.grid[point].push_zerowidth(c);
                }
            }
            Joins::Narrow => {
                self.narrow(point);
                self.grid[point].push_zerowidth(c);
            }
        }
        true
    }

    /// Gives the character at `point` a second cell, and returns where it is then: from the
    /// last column it moves to the next line. Returns `None` if lines don't wrap, so it has no room.
    fn widen(&mut self, point: Point) -> Option<Point> {
        if self.grid[point].flags.contains(Flags::WIDE_CHAR) {
            return Some(point);
        }
        if point.column == self.last_column() && !self.mode.contains(TermMode::LINE_WRAP) {
            return None;
        }

        let mut character = self.grid[point].clone();
        character.flags.remove(Flags::WRAPLINE);
        let mut spacer = character.clone();
        spacer.clear_zerowidth();
        let template = mem::replace(&mut self.grid.cursor.template, spacer);
        self.grid.cursor.point = point;
        self.grid.cursor.input_needs_wrap = false;

        if point.column < self.last_column() {
            self.grid[point].flags.insert(Flags::WIDE_CHAR);
            self.grid.cursor.point.column += 1;
            self.write_flagged(BLANK, Flags::WIDE_CHAR_SPACER);
        } else {
            self.write_flagged(BLANK, Flags::LEADING_WIDE_CHAR_SPACER);
            self.wrapline();
            let start = self.grid.cursor.point;
            self.write_wide(BLANK);
            let cell = &mut self.grid[start];
            *cell = character;
            cell.flags.insert(Flags::WIDE_CHAR);
        }

        let moved = Point::new(self.grid.cursor.point.line, self.grid.cursor.point.column - 1);
        self.advance_cursor();
        self.grid.cursor.template = template;
        Some(moved)
    }

    /// Takes the second cell from the character at `point`.
    fn narrow(&mut self, point: Point) {
        if !self.grid[point].flags.contains(Flags::WIDE_CHAR) {
            return;
        }
        self.grid[point].flags.remove(Flags::WIDE_CHAR);
        self.grid[point.line][point.column + 1].flags.remove(Flags::WIDE_CHAR_SPACER);
        self.grid.cursor.point = Point::new(point.line, point.column + 1);
        self.grid.cursor.input_needs_wrap = false;
    }

    /// Tells the program the terminal's size, if it asked to be told (mode 2048).
    pub fn report_size(&mut self) {
        if self.mode.contains(TermMode::SIZE_REPORTS) {
            self.host.report_size(self.grid.screen_lines(), self.grid.columns());
        }
    }

    fn private_mode_state(&self, mode: u16) -> ModeState {
        match mode {
            47 | 1047 | 1049 => self.mode.contains(TermMode::ALT_SCREEN).into(),
            2026 => self.held.is_some().into(),
            2027 => ModeState::AlwaysSet,
            _ => {
                if let Some(flag) = TermMode::of_private_mode(mode) {
                    self.mode.contains(flag).into()
                } else if let Some(tracking) = MouseTracking::of_private_mode(mode) {
                    (self.mouse.tracking == Some(tracking)).into()
                } else if let Some(format) = MouseFormat::of_private_mode(mode) {
                    (self.mouse.format == format).into()
                } else {
                    ModeState::NotSupported
                }
            }
        }
    }
}

impl Dimensions for Term {
    #[inline]
    fn columns(&self) -> usize {
        self.grid.columns()
    }

    #[inline]
    fn screen_lines(&self) -> usize {
        self.grid.screen_lines()
    }

    #[inline]
    fn total_lines(&self) -> usize {
        self.grid.total_lines()
    }
}

impl Handler for Term {
    /// A character to be displayed.
    #[inline(never)]
    fn input(&mut self, c: char) {
        if c > '\u{ff}' && self.join_cluster(c) {
            return;
        }

        // Drop what takes no cell of its own: controls, and marks that had nothing to join.
        let width = cluster::width(c);
        if width == 0 {
            return;
        }

        // Move cursor to next line.
        if self.grid.cursor.input_needs_wrap {
            self.wrapline();
        }

        // If in insert mode, first shift cells to the right.
        let columns = self.columns();
        if self.mode.contains(TermMode::INSERT) && self.grid.cursor.point.column + width < columns {
            let line = self.grid.cursor.point.line;
            let col = self.grid.cursor.point.column;
            let row = &mut self.grid[line][..];

            for col in (col.0..(columns - width)).rev() {
                row.swap(col + width, col);
            }
        }

        if width == 1 {
            self.write_at_cursor(c);
        } else {
            if self.grid.cursor.point.column + 1 >= columns {
                // Without line wrapping there is no room for the character.
                if !self.mode.contains(TermMode::LINE_WRAP) {
                    self.grid.cursor.input_needs_wrap = true;
                    return;
                }
                // Insert placeholder before wide char if glyph does not fit in this row.
                self.write_flagged(BLANK, Flags::LEADING_WIDE_CHAR_SPACER);
                self.wrapline();
            }
            self.write_wide(c);
        }
        self.advance_cursor();
    }

    #[inline]
    fn decaln(&mut self) {
        for line in (0..self.screen_lines()).map(Line::from) {
            for column in 0..self.columns() {
                let cell = &mut self.grid[line][Column(column)];
                *cell = Cell::default();
                cell.c = 'E';
            }
        }
    }

    #[inline]
    fn goto(&mut self, line: i32, col: usize) {
        let line = Line(line);
        let col = Column(col);

        let (y_offset, max_y) = if self.mode.contains(TermMode::ORIGIN) {
            (self.scroll_region.start, self.scroll_region.end - 1)
        } else {
            (Line(0), self.bottommost_line())
        };

        self.grid.cursor.point.line = cmp::max(cmp::min(line + y_offset, max_y), Line(0));
        self.grid.cursor.point.column = cmp::min(col, self.last_column());
        self.grid.cursor.input_needs_wrap = false;
    }

    #[inline]
    fn goto_line(&mut self, line: i32) {
        self.goto(line, self.grid.cursor.point.column.0)
    }

    #[inline]
    fn goto_col(&mut self, col: usize) {
        self.goto(self.grid.cursor.point.line.0, col)
    }

    #[inline]
    fn insert_blank(&mut self, count: usize) {
        let cursor = &self.grid.cursor;
        let bg = cursor.template.bg;

        // Ensure inserting within terminal bounds
        let count = cmp::min(count, self.columns() - cursor.point.column.0);

        let source = cursor.point.column;
        let destination = cursor.point.column.0 + count;
        let num_cells = self.columns() - destination;

        let line = cursor.point.line;

        let row = &mut self.grid[line][..];

        for offset in (0..num_cells).rev() {
            row.swap(destination + offset, source.0 + offset);
        }

        // Cells were just moved out toward the end of the line;
        // fill in between source and dest with blanks.
        for cell in &mut row[source.0..destination] {
            *cell = bg.into();
        }
    }

    #[inline]
    fn move_up(&mut self, lines: usize) {
        let line = self.grid.cursor.point.line - lines;
        let column = self.grid.cursor.point.column;
        self.goto(line.0, column.0)
    }

    #[inline]
    fn move_down(&mut self, lines: usize) {
        let line = self.grid.cursor.point.line + lines;
        let column = self.grid.cursor.point.column;
        self.goto(line.0, column.0)
    }

    #[inline]
    fn move_forward(&mut self, cols: usize) {
        let last_column = cmp::min(self.grid.cursor.point.column + cols, self.last_column());

        self.grid.cursor.point.column = last_column;
        self.grid.cursor.input_needs_wrap = false;
    }

    #[inline]
    fn move_backward(&mut self, cols: usize) {
        let column = self.grid.cursor.point.column.saturating_sub(cols);

        self.grid.cursor.point.column = Column(column);
        self.grid.cursor.input_needs_wrap = false;
    }

    /// Answers with the level (VT220) and the features (ANSI colors) that Ghostty reports, since
    /// `hc` runs programs with `TERM_PROGRAM=ghostty`.
    #[inline]
    fn identify_terminal(&mut self, intermediate: Option<char>) {
        match intermediate {
            None => self.host.reply("\x1b[?62;22c"),
            Some('>') => self.host.reply("\x1b[>1;0;0c"),
            _ => {}
        }
    }

    #[inline]
    fn report_keyboard_mode(&mut self) {
        self.host.reply(&format!("\x1b[?{}u", self.keyboard.current().bits()));
    }

    #[inline]
    fn push_keyboard_mode(&mut self, mode: KeyboardModes) {
        self.keyboard.push(mode);
    }

    #[inline]
    fn pop_keyboard_modes(&mut self, to_pop: u16) {
        self.keyboard.pop(usize::from(to_pop));
    }

    #[inline]
    fn set_keyboard_mode(&mut self, mode: KeyboardModes, apply: KeyboardModesApplyBehavior) {
        self.keyboard.apply(mode, apply);
    }

    #[inline]
    fn set_modify_other_keys(&mut self, mode: ModifyOtherKeys) {
        self.mode.set(TermMode::MODIFY_OTHER_KEYS, matches!(mode, ModifyOtherKeys::EnableAll));
    }

    #[inline]
    fn device_status(&mut self, arg: usize) {
        match arg {
            5 => self.host.reply("\x1b[0n"),
            6 => {
                let pos = self.grid.cursor.point;
                self.host.reply(&format!("\x1b[{};{}R", pos.line + 1, pos.column + 1));
            }
            _ => {}
        }
    }

    #[inline]
    fn move_down_and_cr(&mut self, lines: usize) {
        let line = self.grid.cursor.point.line + lines;
        self.goto(line.0, 0)
    }

    #[inline]
    fn move_up_and_cr(&mut self, lines: usize) {
        let line = self.grid.cursor.point.line - lines;
        self.goto(line.0, 0)
    }

    /// Insert tab at cursor position.
    #[inline]
    fn put_tab(&mut self, mut count: u16) {
        // A tab after the last column is the same as a linebreak.
        if self.grid.cursor.input_needs_wrap {
            self.wrapline();
            return;
        }

        while self.grid.cursor.point.column < self.columns() && count != 0 {
            count -= 1;

            loop {
                if (self.grid.cursor.point.column + 1) == self.columns() {
                    break;
                }

                self.grid.cursor.point.column += 1;

                if self.tabs[self.grid.cursor.point.column] {
                    break;
                }
            }
        }
    }

    /// Backspace.
    #[inline]
    fn backspace(&mut self) {
        if self.grid.cursor.point.column > Column(0) {
            self.grid.cursor.point.column -= 1;
            self.grid.cursor.input_needs_wrap = false;
        }
    }

    /// Carriage return.
    #[inline]
    fn carriage_return(&mut self) {
        self.grid.cursor.point.column = Column(0);
        self.grid.cursor.input_needs_wrap = false;
    }

    /// Linefeed.
    #[inline]
    fn linefeed(&mut self) {
        let next = self.grid.cursor.point.line + 1;
        if next == self.scroll_region.end {
            self.scroll_up(1);
        } else if next < self.screen_lines() {
            self.grid.cursor.point.line += 1;
        }
    }

    /// Run LF/NL.
    ///
    /// LF/NL mode has some interesting history. According to ECMA-48 4th
    /// edition, in LINE FEED mode,
    ///
    /// > The execution of the formatter functions LINE FEED (LF), FORM FEED
    /// > (FF), LINE TABULATION (VT) cause only movement of the active position in
    /// > the direction of the line progression.
    ///
    /// In NEW LINE mode,
    ///
    /// > The execution of the formatter functions LINE FEED (LF), FORM FEED
    /// > (FF), LINE TABULATION (VT) cause movement to the line home position on
    /// > the following line, the following form, etc. In the case of LF this is
    /// > referred to as the New Line (NL) option.
    ///
    /// Additionally, ECMA-48 4th edition says that this option is deprecated.
    /// ECMA-48 5th edition only mentions this option (without explanation)
    /// saying that it's been removed.
    ///
    /// As an emulator, we need to support it since applications may still rely
    /// on it.
    #[inline]
    fn newline(&mut self) {
        self.linefeed();

        if self.mode.contains(TermMode::LINE_FEED_NEW_LINE) {
            self.carriage_return();
        }
    }

    #[inline]
    fn set_horizontal_tabstop(&mut self) {
        self.tabs[self.grid.cursor.point.column] = true;
    }

    #[inline]
    fn scroll_up(&mut self, lines: usize) {
        let origin = self.scroll_region.start;
        self.scroll_up_relative(origin, lines);
    }

    #[inline]
    fn scroll_down(&mut self, lines: usize) {
        let origin = self.scroll_region.start;
        self.scroll_down_relative(origin, lines);
    }

    #[inline]
    fn insert_blank_lines(&mut self, lines: usize) {
        let origin = self.grid.cursor.point.line;
        if self.scroll_region.contains(&origin) {
            self.scroll_down_relative(origin, lines);
        }
    }

    #[inline]
    fn delete_lines(&mut self, lines: usize) {
        let origin = self.grid.cursor.point.line;
        let lines = cmp::min(self.screen_lines() - origin.0 as usize, lines);

        if lines > 0 && self.scroll_region.contains(&origin) {
            self.scroll_up_relative(origin, lines);
        }
    }

    #[inline]
    fn erase_chars(&mut self, count: usize) {
        let cursor = &self.grid.cursor;

        let start = cursor.point.column;
        let end = cmp::min(start + count, Column(self.columns()));

        // Cleared cells have current background color set.
        let bg = self.grid.cursor.template.bg;
        let line = cursor.point.line;
        let row = &mut self.grid[line];
        for cell in &mut row[start..end] {
            *cell = bg.into();
        }
    }

    #[inline]
    fn delete_chars(&mut self, count: usize) {
        let columns = self.columns();
        let cursor = &self.grid.cursor;
        let bg = cursor.template.bg;

        // Ensure deleting within terminal bounds.
        let count = cmp::min(count, columns);

        let start = cursor.point.column.0;
        let end = cmp::min(start + count, columns - 1);
        let num_cells = columns - end;

        let line = cursor.point.line;
        let row = &mut self.grid[line][..];

        for offset in 0..num_cells {
            row.swap(start + offset, end + offset);
        }

        // Clear last `count` cells in the row. If deleting 1 char, need to delete
        // 1 cell.
        let end = columns - count;
        for cell in &mut row[end..] {
            *cell = bg.into();
        }
    }

    #[inline]
    fn move_backward_tabs(&mut self, count: u16) {
        for _ in 0..count {
            let mut col = self.grid.cursor.point.column;

            if col == 0 {
                break;
            }

            for i in (0..(col.0)).rev() {
                if self.tabs[index::Column(i)] {
                    col = index::Column(i);
                    break;
                }
            }
            self.grid.cursor.point.column = col;
        }
    }

    #[inline]
    fn move_forward_tabs(&mut self, count: u16) {
        let num_cols = self.columns();
        for _ in 0..count {
            let mut col = self.grid.cursor.point.column;

            if col == num_cols - 1 {
                break;
            }

            for i in col.0 + 1..num_cols {
                col = index::Column(i);
                if self.tabs[col] {
                    break;
                }
            }

            self.grid.cursor.point.column = col;
        }
    }

    #[inline]
    fn save_cursor_position(&mut self) {
        self.grid.saved_cursor = self.grid.cursor.clone();
    }

    #[inline]
    fn restore_cursor_position(&mut self) {
        self.grid.cursor = self.grid.saved_cursor.clone();
    }

    #[inline]
    fn clear_line(&mut self, mode: ansi::LineClearMode) {
        let cursor = &self.grid.cursor;
        let bg = cursor.template.bg;
        let point = cursor.point;

        let (left, right) = match mode {
            ansi::LineClearMode::Right if cursor.input_needs_wrap => return,
            ansi::LineClearMode::Right => (point.column, Column(self.columns())),
            ansi::LineClearMode::Left => (Column(0), point.column + 1),
            ansi::LineClearMode::All => (Column(0), Column(self.columns())),
        };

        let row = &mut self.grid[point.line];
        for cell in &mut row[left..right] {
            *cell = bg.into();
        }
    }

    /// Set the indexed color value.
    #[inline]
    fn set_color(&mut self, index: usize, color: Rgb) {
        self.colors.set(index, Some(color));
    }

    /// Respond to a color query escape sequence.
    #[inline]
    fn dynamic_color_sequence(&mut self, prefix: String, index: usize, terminator: &str) {
        let Some(crate::color::Rgb(r, g, b)) = self.colors.at(index) else { return };
        self.host.reply(&format!("\x1b]{prefix};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{terminator}"));
    }

    /// Reset the indexed color to original value.
    #[inline]
    fn reset_color(&mut self, index: usize) {
        self.colors.set(index, None);
    }

    /// Store data into clipboard.
    #[inline]
    fn clipboard_store(&mut self, clipboard: u8, base64: &[u8]) {
        self.host.store_clipboard(clipboard, base64);
    }

    #[inline]
    fn clear_screen(&mut self, mode: ansi::ClearMode) {
        let bg = self.grid.cursor.template.bg;

        let screen_lines = self.screen_lines();

        match mode {
            ansi::ClearMode::Above => {
                let cursor = self.grid.cursor.point;

                // If clearing more than one line.
                if cursor.line > 0 {
                    // Fully clear all lines before the current line.
                    self.grid.reset_region(..cursor.line);
                }

                // Clear up to the current column in the current line.
                let end = cmp::min(cursor.column + 1, Column(self.columns()));
                for cell in &mut self.grid[cursor.line][..end] {
                    *cell = bg.into();
                }
            }
            ansi::ClearMode::Below => {
                let cursor = self.grid.cursor.point;
                for cell in &mut self.grid[cursor.line][cursor.column..] {
                    *cell = bg.into();
                }

                if (cursor.line.0 as usize) < screen_lines - 1 {
                    self.grid.reset_region((cursor.line + 1)..);
                }
            }
            ansi::ClearMode::All => {
                if self.mode.contains(TermMode::ALT_SCREEN) {
                    self.grid.reset_region(..);
                } else {
                    self.grid.clear_viewport();
                }

                self.selection = None;
            }
            ansi::ClearMode::Saved if self.history_size() > 0 => {
                self.grid.clear_history();
                self.epoch += 1;
            }
            // We have no history to clear.
            ansi::ClearMode::Saved => (),
        }
    }

    #[inline]
    fn clear_tabs(&mut self, mode: ansi::TabulationClearMode) {
        match mode {
            ansi::TabulationClearMode::Current => {
                self.tabs[self.grid.cursor.point.column] = false;
            }
            ansi::TabulationClearMode::All => {
                self.tabs.clear_all();
            }
        }
    }

    /// Reset all important fields in the term struct.
    #[inline]
    fn reset_state(&mut self) {
        if self.mode.contains(TermMode::ALT_SCREEN) {
            mem::swap(&mut self.grid, &mut self.inactive_grid);
        }
        self.active_charset = CharsetIndex::default();
        self.cursor_shape = None;
        self.grid.reset();
        self.inactive_grid.reset();
        self.scroll_region = Line(0)..Line(self.screen_lines() as i32);
        self.tabs = TabStops::new(self.columns());
        self.title_stack.clear();
        self.title = None;
        self.selection = None;
        self.keyboard = KeyboardStack::default();
        self.inactive_keyboard = KeyboardStack::default();
        self.mouse = MouseModes::default();
        self.held = None;
        self.mode = TermMode::default();
        self.colors.reset();
        self.epoch += 1;
    }

    #[inline]
    fn reverse_index(&mut self) {
        // If cursor is at the top.
        if self.grid.cursor.point.line == self.scroll_region.start {
            self.scroll_down(1);
        } else {
            self.grid.cursor.point.line = cmp::max(self.grid.cursor.point.line - 1, Line(0));
        }
    }

    #[inline]
    fn set_hyperlink(&mut self, hyperlink: Option<Hyperlink>) {
        self.grid.cursor.template.set_hyperlink(hyperlink.map(|link| link.uri.into()));
    }

    /// Set a terminal attribute.
    #[inline]
    fn terminal_attribute(&mut self, attr: Attr) {
        let cursor = &mut self.grid.cursor;
        match attr {
            Attr::Foreground(color) => cursor.template.fg = color,
            Attr::Background(color) => cursor.template.bg = color,
            Attr::UnderlineColor(color) => cursor.template.set_underline_color(color),
            Attr::Reset => {
                cursor.template.fg = Color::Named(NamedColor::Foreground);
                cursor.template.bg = Color::Named(NamedColor::Background);
                cursor.template.flags = Flags::empty();
                cursor.template.set_underline_color(None);
            }
            Attr::Reverse => cursor.template.flags.insert(Flags::INVERSE),
            Attr::CancelReverse => cursor.template.flags.remove(Flags::INVERSE),
            Attr::Bold => cursor.template.flags.insert(Flags::BOLD),
            Attr::Dim => cursor.template.flags.insert(Flags::DIM),
            Attr::CancelBoldDim => cursor.template.flags.remove(Flags::BOLD.union(Flags::DIM)),
            Attr::Italic => cursor.template.flags.insert(Flags::ITALIC),
            Attr::CancelItalic => cursor.template.flags.remove(Flags::ITALIC),
            Attr::Underline => cursor.template.set_underline(Flags::UNDERLINE),
            // The parser reads SGR 21 as "not bold". Programs that send it want a double underline.
            Attr::DoubleUnderline | Attr::CancelBold => cursor.template.set_underline(Flags::DOUBLE_UNDERLINE),
            Attr::Undercurl => cursor.template.set_underline(Flags::UNDERCURL),
            Attr::DottedUnderline => cursor.template.set_underline(Flags::DOTTED_UNDERLINE),
            Attr::DashedUnderline => cursor.template.set_underline(Flags::DASHED_UNDERLINE),
            Attr::CancelUnderline => cursor.template.set_underline(Flags::empty()),
            Attr::Hidden => cursor.template.flags.insert(Flags::HIDDEN),
            Attr::CancelHidden => cursor.template.flags.remove(Flags::HIDDEN),
            Attr::Strike => cursor.template.flags.insert(Flags::STRIKEOUT),
            Attr::CancelStrike => cursor.template.flags.remove(Flags::STRIKEOUT),
            _ => {}
        }
    }

    #[inline]
    fn set_private_mode(&mut self, mode: PrivateMode) {
        let mode = mode.raw();
        match mode {
            3 => self.deccolm(),
            47 | 1047 | 1049 if !self.mode.contains(TermMode::ALT_SCREEN) => self.swap_alt(),
            1048 => self.save_cursor_position(),
            2026 => self.hold(),
            _ => {}
        }
        if let Some(flag) = TermMode::of_private_mode(mode) {
            self.mode.insert(flag);
            match flag {
                TermMode::ORIGIN => self.goto(0, 0),
                TermMode::SIZE_REPORTS => self.report_size(),
                _ => {}
            }
        }
        self.mouse.set(mode);
    }

    #[inline]
    fn unset_private_mode(&mut self, mode: PrivateMode) {
        let mode = mode.raw();
        match mode {
            3 => self.deccolm(),
            47 | 1047 | 1049 if self.mode.contains(TermMode::ALT_SCREEN) => self.swap_alt(),
            1048 => self.restore_cursor_position(),
            2026 => self.held = None,
            _ => {}
        }
        if let Some(flag) = TermMode::of_private_mode(mode) {
            self.mode.remove(flag);
        }
        self.mouse.unset(mode);
    }

    #[inline]
    fn report_private_mode(&mut self, mode: PrivateMode) {
        let mode = mode.raw();
        let state = self.private_mode_state(mode);
        self.host.reply(&format!("\x1b[?{mode};{}$y", state as u8));
    }

    #[inline]
    fn set_mode(&mut self, mode: ansi::Mode) {
        if let Some(flag) = ansi_mode(mode) {
            self.mode.insert(flag);
        }
    }

    #[inline]
    fn unset_mode(&mut self, mode: ansi::Mode) {
        if let Some(flag) = ansi_mode(mode) {
            self.mode.remove(flag);
        }
    }

    #[inline]
    fn report_mode(&mut self, mode: ansi::Mode) {
        let state = ansi_mode(mode).map_or(ModeState::NotSupported, |flag| self.mode.contains(flag).into());
        self.host.reply(&format!("\x1b[{};{}$y", mode.raw(), state as u8));
    }

    #[inline]
    fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>) {
        // Fallback to the last line as default.
        let bottom = bottom.unwrap_or_else(|| self.screen_lines());

        if top >= bottom {
            return;
        }

        // Bottom should be included in the range, but range end is not
        // usually included. One option would be to use an inclusive
        // range, but instead we just let the open range end be 1
        // higher.
        let start = Line(top as i32 - 1);
        let end = Line(bottom as i32);

        let screen_lines = Line(self.screen_lines() as i32);
        self.scroll_region.start = cmp::min(start, screen_lines);
        self.scroll_region.end = cmp::min(end, screen_lines);
        self.goto(0, 0);
    }

    #[inline]
    fn configure_charset(&mut self, index: CharsetIndex, charset: StandardCharset) {
        self.grid.cursor.charsets[index] = charset;
    }

    #[inline]
    fn set_active_charset(&mut self, index: CharsetIndex) {
        self.active_charset = index;
    }

    #[inline]
    fn set_cursor_style(&mut self, style: Option<CursorStyle>) {
        self.cursor_shape = style.map(|style| style.shape);
    }

    #[inline]
    fn set_cursor_shape(&mut self, shape: CursorShape) {
        self.cursor_shape = Some(shape);
    }

    #[inline]
    fn set_title(&mut self, title: Option<String>) {
        self.title = title;
        self.host.title_changed = true;
    }

    #[inline]
    fn push_title(&mut self) {
        if self.title_stack.len() >= STACK_MAX_DEPTH {
            self.title_stack.remove(0);
        }
        self.title_stack.push(self.title.clone());
    }

    #[inline]
    fn pop_title(&mut self) {
        if let Some(popped) = self.title_stack.pop() {
            self.set_title(popped);
        }
    }

    #[inline]
    fn text_area_size_pixels(&mut self) {
        self.host.reply_text_area_pixels(self.grid.screen_lines(), self.grid.columns());
    }

    #[inline]
    fn text_area_size_chars(&mut self) {
        self.host.reply(&format!("\x1b[8;{};{}t", self.screen_lines(), self.columns()));
    }
}

/// The state of a mode, as a program reads it (DECRPM).
#[repr(u8)]
#[derive(Debug, Clone, Copy)]
enum ModeState {
    NotSupported = 0,
    Set = 1,
    Reset = 2,
    /// The mode is on and cannot be turned off.
    AlwaysSet = 3,
}

impl From<bool> for ModeState {
    fn from(value: bool) -> Self {
        if value { Self::Set } else { Self::Reset }
    }
}

fn ansi_mode(mode: ansi::Mode) -> Option<TermMode> {
    match mode {
        ansi::Mode::Named(NamedMode::Insert) => Some(TermMode::INSERT),
        ansi::Mode::Named(NamedMode::LineFeedNewLine) => Some(TermMode::LINE_FEED_NEW_LINE),
        ansi::Mode::Unknown(_) => None,
    }
}

struct TabStops {
    tabs: Vec<bool>,
}

impl TabStops {
    #[inline]
    fn new(columns: usize) -> TabStops {
        TabStops { tabs: (0..columns).map(|i| i % INITIAL_TABSTOPS == 0).collect() }
    }

    /// Remove all tabstops.
    #[inline]
    fn clear_all(&mut self) {
        self.tabs.fill(false);
    }

    /// Increase tabstop capacity.
    #[inline]
    fn resize(&mut self, columns: usize) {
        let mut index = self.tabs.len();
        self.tabs.resize_with(columns, || {
            let is_tabstop = index.is_multiple_of(INITIAL_TABSTOPS);
            index += 1;
            is_tabstop
        });
    }
}

impl Index<Column> for TabStops {
    type Output = bool;

    fn index(&self, index: Column) -> &bool {
        &self.tabs[index.0]
    }
}

impl IndexMut<Column> for TabStops {
    fn index_mut(&mut self, index: Column) -> &mut bool {
        self.tabs.index_mut(index.0)
    }
}

#[cfg(test)]
mod recordings;

#[cfg(test)]
mod tests {
    use super::*;

    use vte::ansi::{CharsetIndex, Handler, StandardCharset};

    use crate::color::Rgb;

    fn terminal(columns: usize, lines: usize) -> Term {
        let theme = Theme {
            fg: Rgb(255, 255, 255),
            bg: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            selection_bg: Rgb(0, 0, 255),
            palette16: [Rgb(0, 0, 0); 16],
            minimum_contrast: 1.0,
        };
        Term::new(10_000, &(lines, columns), &theme)
    }

    #[test]
    fn input_line_drawing_character() {
        let mut term = terminal(7, 17);
        let cursor = Point::new(Line(0), Column(0));
        term.configure_charset(CharsetIndex::G0, StandardCharset::SpecialCharacterAndLineDrawing);
        term.input('a');

        assert_eq!(term.grid()[cursor].c, '▒');
    }

    #[test]
    fn clearing_viewport_keeps_history_position() {
        let mut term = terminal(10, 20);

        // Create 10 lines of scrollback.
        for _ in 0..29 {
            term.newline();
        }

        // Change the display area.
        term.scroll_display(Scroll::Top);

        assert_eq!(term.grid.display_offset(), 10);

        // Clear the viewport.
        term.clear_screen(ansi::ClearMode::All);

        assert_eq!(term.grid.display_offset(), 10);
    }

    #[test]
    fn clearing_the_screen_moves_only_its_lines_with_content_to_the_scrollback() {
        // Setup
        let mut empty = terminal(10, 20);
        let mut written = terminal(10, 20);
        written.newline();
        written.input('a');

        // Execute
        empty.clear_screen(ansi::ClearMode::All);
        written.clear_screen(ansi::ClearMode::All);
        let after_one_clear = written.history_size();
        written.clear_screen(ansi::ClearMode::All);

        // Assert
        assert_eq!(empty.history_size(), 0);
        assert_eq!(after_one_clear, 2);
        assert_eq!(written.history_size(), 2);
    }

    #[test]
    fn clearing_scrollback_resets_display_offset() {
        let mut term = terminal(10, 20);

        // Create 10 lines of scrollback.
        for _ in 0..29 {
            term.newline();
        }

        // Change the display area.
        term.scroll_display(Scroll::Top);

        assert_eq!(term.grid.display_offset(), 10);

        // Clear the scrollback buffer.
        term.clear_screen(ansi::ClearMode::Saved);

        assert_eq!(term.grid.display_offset(), 0);
    }

    #[test]
    fn clear_saved_lines() {
        let mut term = terminal(7, 17);

        // Add one line of scrollback.
        term.grid.scroll_up(&(Line(0)..Line(1)), 1);

        // Clear the history.
        term.clear_screen(ansi::ClearMode::Saved);

        // Make sure that there is nothing to scroll to.
        term.grid.scroll_display(Scroll::Top);

        assert_eq!(term.grid.display_offset(), 0);
    }

    #[test]
    fn grow_lines_updates_active_cursor_pos() {
        let mut term = terminal(100, 10);

        // Create 10 lines of scrollback.
        for _ in 0..19 {
            term.newline();
        }
        assert_eq!(term.history_size(), 10);
        assert_eq!(term.grid.cursor.point, Point::new(Line(9), Column(0)));

        // Increase visible lines.
        term.resize((30, 100));

        assert_eq!(term.history_size(), 0);
        assert_eq!(term.grid.cursor.point, Point::new(Line(19), Column(0)));
    }

    #[test]
    fn grow_lines_updates_inactive_cursor_pos() {
        let mut term = terminal(100, 10);

        // Create 10 lines of scrollback.
        for _ in 0..19 {
            term.newline();
        }
        assert_eq!(term.history_size(), 10);
        assert_eq!(term.grid.cursor.point, Point::new(Line(9), Column(0)));

        // Enter alt screen.
        term.set_private_mode(ansi::PrivateMode::Unknown(1049));

        // Increase visible lines.
        term.resize((30, 100));

        // Leave alt screen.
        term.unset_private_mode(ansi::PrivateMode::Unknown(1049));

        assert_eq!(term.history_size(), 0);
        assert_eq!(term.grid.cursor.point, Point::new(Line(19), Column(0)));
    }

    #[test]
    fn shrink_lines_updates_active_cursor_pos() {
        let mut term = terminal(100, 10);

        // Create 10 lines of scrollback.
        for _ in 0..19 {
            term.newline();
        }
        assert_eq!(term.history_size(), 10);
        assert_eq!(term.grid.cursor.point, Point::new(Line(9), Column(0)));

        // Increase visible lines.
        term.resize((5, 100));

        assert_eq!(term.history_size(), 15);
        assert_eq!(term.grid.cursor.point, Point::new(Line(4), Column(0)));
    }

    #[test]
    fn shrink_lines_updates_inactive_cursor_pos() {
        let mut term = terminal(100, 10);

        // Create 10 lines of scrollback.
        for _ in 0..19 {
            term.newline();
        }
        assert_eq!(term.history_size(), 10);
        assert_eq!(term.grid.cursor.point, Point::new(Line(9), Column(0)));

        // Enter alt screen.
        term.set_private_mode(ansi::PrivateMode::Unknown(1049));

        // Increase visible lines.
        term.resize((5, 100));

        // Leave alt screen.
        term.unset_private_mode(ansi::PrivateMode::Unknown(1049));

        assert_eq!(term.history_size(), 15);
        assert_eq!(term.grid.cursor.point, Point::new(Line(4), Column(0)));
    }

    #[test]
    fn window_title() {
        let mut term = terminal(7, 17);

        // Title None by default.
        assert_eq!(term.title, None);

        // Title can be set.
        term.set_title(Some("Test".into()));
        assert_eq!(term.title, Some("Test".into()));

        // Title can be pushed onto stack.
        term.push_title();
        term.set_title(Some("Next".into()));
        assert_eq!(term.title, Some("Next".into()));
        assert_eq!(term.title_stack.first().unwrap(), &Some("Test".into()));

        // Title can be popped from stack and set as the window title.
        term.pop_title();
        assert_eq!(term.title, Some("Test".into()));
        assert!(term.title_stack.is_empty());

        // Title stack doesn't grow infinitely.
        for _ in 0..4097 {
            term.push_title();
        }
        assert_eq!(term.title_stack.len(), 4096);

        // Title and title stack reset when terminal state is reset.
        term.push_title();
        term.reset_state();
        assert_eq!(term.title, None);
        assert!(term.title_stack.is_empty());

        // Title stack pops back to default.
        term.title = None;
        term.push_title();
        term.set_title(Some("Test".into()));
        term.pop_title();
        assert_eq!(term.title, None);

        // Title can be reset to default.
        term.title = Some("Test".into());
        term.set_title(None);
        assert_eq!(term.title, None);
    }

    #[test]
    fn clear_screen_above_from_second_line() {
        let mut term = terminal(4, 3);
        for (line, text) in ["abcd", "efgh", "ijkl"].into_iter().enumerate() {
            term.goto(line as i32, 0);
            text.chars().for_each(|c| term.input(c));
        }
        term.goto(1, 2);
        term.clear_screen(ansi::ClearMode::Above);

        assert_eq!(term.grid[Line(0)][Column(0)].c, ' ');
        assert_eq!(term.grid[Line(0)][Column(3)].c, ' ');
        assert_eq!(term.grid[Line(1)][Column(0)].c, ' ');
        assert_eq!(term.grid[Line(1)][Column(2)].c, ' ');
        assert_eq!(term.grid[Line(1)][Column(3)].c, 'h');
        assert_eq!(term.grid[Line(2)][Column(0)].c, 'i');
    }
}
