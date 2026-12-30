//! Draws the model into the terminal's cells: the head, the swappable slot widget, the active panel (log or board),
//! and the key hints.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use crate::board::{
    BoardAttachment, BoardAttachmentKind, BoardFeedItem, BoardMessage, BoardSpeaker, BoardStatus, BoardThreadDetail,
    BoardUrgency, Panel, SlotContext, SlotWidget,
};
use crate::composition::{Composition, Shown};
use crate::draft::Draft;
use crate::geometry::{Areas, Cell, Geometry, MILLI};
use crate::graph::{GraphViewState, render_graph};
use crate::keys::{HINTS_WIDTH, REMINDER_CHOICES, hints};
use crate::log::{LogLine, Tone, clock};
use crate::model::{LastPass, Model, Phase, Prompt, Screen, StepState, UsageLimit, UsageLimits};
use egregore_contracts::DaemonPollingState;
use egregore_style::palette::{
    BAUHAUS_BLUE, BAUHAUS_RED, BAUHAUS_YELLOW, CONCRETE, Mode, ModeChoice, Rgb, WORKSHOP_GOLD,
};
use egregore_style::probe::Images;
use egregore_style::text::TextStyles;

/// Marks the active selection or running startup step.
const IN_HAND: &str = "▌";
/// Columns from a log line's start to its text.
const LOG_TEXT: u16 = 18;
/// The most diff lines a file request shows under each file.
const DIFF_ROWS: usize = 12;
/// Rows a reply being written may take; a longer one shows its end.
const PROMPT_ROWS: usize = 6;
/// Rows each thread takes in the board's feed.
const FEED_ROWS: u16 = 2;
/// Height reserved for the compact default slot widget above the main panel.
const SLOT_ROWS: u16 = 4;

/// What a frame drew that the interface needs afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Drawn {
    /// Whether the composition shows behind the text.
    pub(crate) shows: Shown,
    /// Where the slot widget's board link is, for clicks.
    pub(crate) board_link: Option<Rect>,
    /// Rows of the open thread above the top of the pane when it shows the oldest.
    pub(crate) thread_overflow: usize,
    /// Columns the reply being written wraps to.
    pub(crate) prompt_width: u16,
}

impl Default for Drawn {
    fn default() -> Self {
        Self { shows: Shown::No, board_link: None, thread_overflow: 0, prompt_width: 0 }
    }
}

/// How the interface draws: its mode, whether the composition is an image behind the text, and the cell size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) mode: Mode,
    pub(crate) images: Images,
    pub(crate) cell: Cell,
}

impl Look {
    /// Returns this look drawn in the mode `choice` picks on a terminal with `background`.
    pub(crate) fn in_mode(self, choice: ModeChoice, background: Option<Rgb>) -> Self {
        Self { mode: choice.resolve(background), ..self }
    }
}

/// Whether the text areas sit around the composition, or the pane is too small and the text covers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    Composition,
    Compact,
}

/// The rectangles the screen is laid out in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    main: Rect,
    keys: Rect,
    slot: Rect,
    fit: Fit,
}

impl Layout {
    fn of(look: &Look, cols: u16, rows: u16) -> Self {
        let geometry = Geometry::new(u32::from(cols) * look.cell.width, u32::from(rows) * look.cell.height);
        let wide = u32::from(cols) > 3 * u32::from(rows);
        let areas = Areas::new(&geometry, look.cell, cols, rows, if wide { 0 } else { 72 });
        let main_rows = rows.saturating_sub(2).saturating_sub(areas.log_row);
        let keys = Rect::new(areas.log_col, rows.saturating_sub(1), areas.log_width, 1);
        if wide {
            let main_width = areas.log_width.saturating_sub(48).min(96);
            let slot_col = areas.log_col + main_width + 6;
            let slot = Rect::new(slot_col, 1, cols.saturating_sub(slot_col + 3), rows.saturating_sub(3));
            let layout = Self {
                main: Rect::new(areas.log_col, areas.log_row, main_width, main_rows),
                keys,
                slot,
                fit: Fit::Composition,
            };
            return if main_width >= 40 && slot.width >= 30 && main_rows >= 6 {
                layout
            } else {
                Self::compact(cols, rows)
            };
        }
        let slot_rows = areas.log_row.saturating_sub(6).min(SLOT_ROWS + 2);
        let slot_width = areas.before_bar(4 + slot_rows.min(22), 3).min(96);
        let layout = Self {
            main: Rect::new(areas.log_col, areas.log_row, areas.log_width, main_rows),
            keys,
            slot: Rect::new(3, 4, slot_width, slot_rows),
            fit: Fit::Composition,
        };
        if areas.log_width >= 40 && slot_width >= 30 && main_rows >= 6 {
            return layout;
        }
        Self::stacked(&areas, cols, rows).unwrap_or_else(|| Self::compact(cols, rows))
    }

    fn stacked(areas: &Areas, cols: u16, rows: u16) -> Option<Self> {
        const LEFT: u16 = 3;
        const TOP: u16 = 4;
        let width_at = |row: u16| areas.before_bar(row, LEFT).min(cols.saturating_sub(LEFT * 2)).min(96);
        let last = (TOP..rows.saturating_sub(1)).take_while(|row| width_at(*row) >= HINTS_WIDTH).last()?;
        let room = last.checked_sub(TOP)?;
        if room < 12 {
            return None;
        }
        let slot_rows = SLOT_ROWS.min(room / 3);
        let main_top = TOP + slot_rows + 1;
        let main_rows = last.saturating_sub(main_top + 1);
        Some(Self {
            slot: Rect::new(LEFT, TOP, width_at(TOP + slot_rows), slot_rows),
            main: Rect::new(LEFT, main_top, width_at(main_top + main_rows), main_rows),
            keys: Rect::new(LEFT, last, width_at(last), 1),
            fit: Fit::Composition,
        })
    }

    fn compact(cols: u16, rows: u16) -> Self {
        let width = cols.saturating_sub(4);
        let slot_rows = SLOT_ROWS.min(rows.saturating_sub(8));
        let main_top = 4 + slot_rows + 1;
        Self {
            slot: Rect::new(2, 4, width, slot_rows),
            main: Rect::new(2, main_top, width, rows.saturating_sub(main_top + 2)),
            keys: Rect::new(2, rows.saturating_sub(1), width, 1),
            fit: Fit::Compact,
        }
    }
}

/// Draws `model` over the whole of `area`, returning whether the composition shows and the clickable board link rect.
pub(crate) fn draw(
    model: &Model,
    look: &Look,
    composition: &Composition,
    slot_widget: &dyn SlotWidget,
    area: Rect,
    buf: &mut Buffer,
) -> Drawn {
    let mut canvas = Canvas { buf, area, look: *look, styles: TextStyles::of(look.mode), shift: 0 };
    canvas.fill(area, look.mode.ground());
    if model.screen == Screen::Config {
        let config = Rect::new(3, 1, area.width.saturating_sub(6), area.height.saturating_sub(3));
        canvas.config(config, model);
        canvas.keys(Rect::new(3, area.height.saturating_sub(1), config.width, 1), model);
        return Drawn::default();
    }
    let layout = Layout::of(look, area.width, area.height);
    if layout.fit == Fit::Composition && look.images == Images::TextOnly {
        canvas.composition_in_cells(composition);
    }
    canvas.head(model);
    let mut thread_overflow = 0;
    let board_link = if model.phase == Phase::Running {
        let ctx = SlotContext {
            unread_posts: model.unread(),
            working_agents: model.agents.working,
            waiting_agents: model.agents.waiting,
            archons_active: model.agents.archons_active,
            archons_total: model.agents.archons_total,
            aeon: &model.agents.aeon,
            mode: look.mode,
        };
        let rect = slot_widget.render(layout.slot, &ctx, canvas.buf);
        match model.panel {
            Panel::Log => {
                let below = canvas.usage_limits(layout.main, model);
                canvas.log(below, model);
            }
            Panel::Board => thread_overflow = canvas.board(above_prompt(layout.main, layout.keys, model), model),
            Panel::Graph => render_graph(
                layout.main,
                GraphViewState {
                    graphs: &model.graphs,
                    project_idx: model.graph_project,
                    selected: model.graph_selected,
                    scroll_x: model.graph_scroll_x,
                    scroll_y: model.graph_scroll_y,
                    mode: look.mode,
                },
                canvas.buf,
            ),
        }
        rect
    } else {
        canvas.steps(layout.main, model);
        None
    };
    canvas.keys(layout.keys, model);
    let shows = if layout.fit == Fit::Composition { Shown::Yes } else { Shown::No };
    Drawn { shows, board_link, thread_overflow, prompt_width: layout.keys.width }
}

/// Returns `main` above the reply being written, so the thread moves up rather than hiding behind it.
fn above_prompt(main: Rect, keys: Rect, model: &Model) -> Rect {
    let Some(draft) = model.prompt.draft() else {
        return main;
    };
    let rows = draft.rows_and_cursor(usize::from(keys.width)).0.len().min(PROMPT_ROWS);
    // The rule and every row above the bottom line, plus a blank row between the thread and the rule.
    let rule = keys.y.saturating_sub(u16::try_from(rows).unwrap_or(0));
    let bottom = rule.saturating_sub(1).min(main.bottom());
    Rect { height: bottom.saturating_sub(main.y), ..main }
}

/// Returns the rows that say when agents can start again and which usage limits are reached. The limits share rows as
/// far as they fit in `width`, and a row breaks inside a limit only when that limit alone is wider.
fn limit_rows(limits: &UsageLimits, width: usize) -> Vec<String> {
    const BETWEEN: &str = " · ";
    let mut rows = Vec::new();
    if let Some(until) = &limits.no_agents_until {
        rows.extend(wrap(&format!("no agents can start until {until}"), width));
    }
    let mut row = String::new();
    for UsageLimit { name, until } in &limits.reached {
        let limit = format!("{name} at usage limit until {until}");
        if !row.is_empty() && usize::from(width_of(&row) + width_of(BETWEEN) + width_of(&limit)) > width {
            rows.extend(wrap(&std::mem::take(&mut row), width));
        }
        if !row.is_empty() {
            row.push_str(BETWEEN);
        }
        row.push_str(&limit);
    }
    if !row.is_empty() {
        rows.extend(wrap(&row, width));
    }
    rows
}

/// One screen row of the log: a line's first wrapped row with its time and verb, a continuation row, or a blank.
enum LogRow<'a> {
    First(&'a LogLine, String),
    Rest(&'a LogLine, String),
    Gap,
}

/// Returns the last `height` rows of the log shown above `model.log_back`, wrapping only the lines that reach them.
///
/// A gap opens above a line that wraps or follows a line that wraps, but never above the oldest line.
fn log_rows(model: &Model, text_width: usize, height: usize) -> Vec<LogRow<'_>> {
    let shown = model.log.len().saturating_sub(model.log_back);
    let mut newest_first =
        model.log.iter().take(shown).rev().map(|line| (line, wrap(&line.text, text_width))).peekable();
    let mut rows = Vec::new();
    while rows.len() < height
        && let Some((line, wrapped)) = newest_first.next()
    {
        let wraps = wrapped.len() > 1;
        let mut wrapped = wrapped.into_iter();
        let first = wrapped.next().unwrap_or_default();
        rows.extend(wrapped.rev().map(|rest| LogRow::Rest(line, rest)));
        rows.push(LogRow::First(line, first));
        let gap = newest_first.peek().is_some_and(|(_, before)| wraps || before.len() > 1);
        if gap {
            rows.push(LogRow::Gap);
        }
    }
    rows.truncate(height);
    rows.reverse();
    rows
}

struct Canvas<'a> {
    buf: &'a mut Buffer,
    /// The cells drawing may touch.
    area: Rect,
    look: Look,
    styles: TextStyles,
    /// Rows scrolled off the top: text put at row `y` lands at `y - shift`.
    shift: u16,
}

impl Canvas<'_> {
    fn put(&mut self, x: u16, y: u16, text: &str, style: Style, width: u16) -> u16 {
        let Some(y) = y.checked_sub(self.shift) else {
            return x;
        };
        if y < self.area.y || y >= self.area.bottom() || x >= self.area.right() || width == 0 {
            return x;
        }
        let room = usize::from(width.min(self.area.right() - x));
        if Line::from(text).width() <= room {
            return self.buf.set_stringn(x, y, text, room, style).0;
        }
        let end = self.buf.set_stringn(x, y, text, room.saturating_sub(1), style).0;
        self.buf.set_stringn(end, y, "…", 1, style).0
    }

    fn fill(&mut self, rect: Rect, colour: Rgb) {
        let rect = rect.intersection(self.area);
        self.buf.set_style(rect, Style::new().bg(colour.color()));
    }

    fn composition_in_cells(&mut self, composition: &Composition) {
        self.fill(self.area, self.look.mode.ground());
        let cell = self.look.cell;
        let geometry =
            Geometry::new(u32::from(self.area.width) * cell.width, u32::from(self.area.height) * cell.height);
        for y in 0..self.area.height {
            for x in 0..self.area.width {
                let centre = |at: u16, size: u32| (i64::from(at) * i64::from(size) + i64::from(size) / 2) * MILLI;
                if let Some(colour) = composition.band_at(&geometry, centre(x, cell.width), centre(y, cell.height)) {
                    self.fill(Rect::new(x, y, 1, 1), colour);
                }
            }
        }
    }

    fn head(&mut self, model: &Model) {
        let status = match (model.phase, model.polling) {
            (Phase::Initializing, _) => "[egregore: initializing]".to_owned(),
            (Phase::Starting, _) => "starting".to_owned(),
            (Phase::Running, DaemonPollingState::Paused) => "paused".to_owned(),
            (Phase::Running, DaemonPollingState::Stopped) => match model.agents.stopping {
                0 => "stopped".to_owned(),
                left => format!("stopping · {left} left"),
            },
            (Phase::Running, DaemonPollingState::Polling) if model.limits.no_agents_until.is_some() => {
                "waiting for a usage limit to reset".to_owned()
            }
            (Phase::Running, DaemonPollingState::Polling) => {
                model.last_pass.as_ref().map_or_else(|| "polling".to_owned(), pass_status)
            }
        };
        self.put(3, 1, "egregore", self.styles.bold, 40);
        self.put(3, 2, &status, self.styles.quiet, 60);
    }

    fn steps(&mut self, rect: Rect, model: &Model) {
        let first = model.steps.len().saturating_sub(usize::from(rect.height));
        for (row, step) in (rect.y..).zip(model.steps.iter().skip(first)) {
            self.put(rect.x, row, &step.label, self.styles.quiet, 9);
            let (text, style) = match step.state {
                StepState::Running => {
                    self.put(rect.x.saturating_sub(1), row, IN_HAND, Style::new().fg(WORKSHOP_GOLD.color()), 1);
                    (format!("{} …", step.text), self.styles.ink)
                }
                StepState::Done => (step.text.clone(), self.styles.ink),
                StepState::Warning => {
                    self.put(rect.x.saturating_sub(1), row, "!", self.styles.red, 1);
                    (step.text.clone(), self.styles.red)
                }
            };
            self.put(rect.x + 10, row, &text, style, rect.width.saturating_sub(10));
        }
    }

    /// Draws the usage limits at the top of `rect` and returns the room under them, after a blank row. Without any,
    /// that is all of `rect`.
    fn usage_limits(&mut self, rect: Rect, model: &Model) -> Rect {
        let rows = limit_rows(&model.limits, usize::from(rect.width));
        if rows.is_empty() {
            return rect;
        }
        for (y, row) in (rect.y..rect.bottom()).zip(&rows) {
            self.put(rect.x, y, row, self.styles.red, rect.width);
        }
        let taken = u16::try_from(rows.len() + 1).unwrap_or(u16::MAX).min(rect.height);
        Rect { y: rect.y + taken, height: rect.height - taken, ..rect }
    }

    /// Draws the queue the last pass left above the log, and returns the room below it.
    fn queue(&mut self, rect: Rect, model: &Model) -> Rect {
        let queue = model.last_pass.as_ref().map_or(&[][..], |pass| pass.queue.as_slice());
        let room = usize::from(rect.height / 3);
        let shown = queue.len().min(room);
        let mut top = rect.y;
        for (row, sentence) in (rect.y..).zip(&queue[..shown]) {
            self.put(rect.x, row, sentence, self.styles.quiet, rect.width);
            top = row + 1;
        }
        if shown > 0 {
            top += 1;
        }
        Rect { y: top, height: rect.bottom().saturating_sub(top), ..rect }
    }

    fn log(&mut self, rect: Rect, model: &Model) {
        let mut rect = self.queue(rect, model);
        if model.log_back > 0 && rect.height > 0 {
            rect.height -= 1;
            let newer = format!("↓ {} newer", model.log_back);
            self.put(
                rect.x + LOG_TEXT + 2,
                rect.bottom(),
                &newer,
                self.styles.quiet,
                rect.width.saturating_sub(LOG_TEXT + 2),
            );
        }
        let rows =
            log_rows(model, usize::from(rect.width.saturating_sub(LOG_TEXT + 2)).max(8), usize::from(rect.height));
        for (row, entry) in (rect.y..).zip(rows) {
            match entry {
                LogRow::Gap => {}
                LogRow::First(line, first) => self.log_line(rect, row, line, &first),
                LogRow::Rest(line, rest) => {
                    let style = self.text_style(line.tone);
                    self.put(rect.x + LOG_TEXT + 2, row, &rest, style, rect.width.saturating_sub(LOG_TEXT + 2));
                }
            }
        }
    }

    /// Draws the board panel: the open thread, or else the ranked feed. Returns the open thread's rows above the pane
    /// when it shows the oldest, or 0.
    fn board(&mut self, rect: Rect, model: &Model) -> usize {
        if rect.height == 0 || rect.width == 0 {
            return 0;
        }
        if let Some(detail) = &model.open_thread {
            return self.thread_window(rect, detail, model);
        }
        self.feed(rect, model);
        0
    }

    fn feed(&mut self, rect: Rect, model: &Model) {
        self.put(rect.x, rect.y, "board", self.styles.bold, rect.width);
        let list_top = rect.y + 2;
        if model.feed.is_empty() {
            self.put(rect.x, list_top, "no posts", self.styles.quiet, rect.width);
            return;
        }
        let visible = usize::from(rect.bottom().saturating_sub(list_top) / FEED_ROWS).max(1);
        let start = model.selected.saturating_sub(visible - 1);
        for (offset, item) in model.feed.iter().enumerate().skip(start).take(visible) {
            let row = list_top + u16::try_from(offset - start).map_or(u16::MAX, |n| n.saturating_mul(FEED_ROWS));
            let title_style =
                if offset == model.selected || item.is_unread() { self.styles.bold } else { self.styles.ink };
            if offset == model.selected {
                let marker = Style::new().fg(WORKSHOP_GOLD.color());
                self.put(rect.x.saturating_sub(1), row, IN_HAND, marker, 1);
                self.put(rect.x.saturating_sub(1), row + 1, IN_HAND, marker, 1);
            }
            self.feed_item(rect, row, item, title_style, model.now);
        }
    }

    /// Draws one thread of the feed on two rows: its urgency, title, and age, then where it is and what it holds.
    fn feed_item(&mut self, rect: Rect, row: u16, item: &BoardFeedItem, title_style: Style, now: u64) {
        let (badge, badge_color) = match item.urgency {
            BoardUrgency::Urgent => ("!", BAUHAUS_RED),
            BoardUrgency::Blocking => ("●", BAUHAUS_YELLOW),
            BoardUrgency::Normal => ("·", CONCRETE),
        };
        self.put(rect.x, row, badge, Style::new().fg(badge_color.color()), 1);
        let age = ago(now, item.last_activity_at);
        let age_x = rect.right().saturating_sub(width_of(&age));
        let status = if item.status == BoardStatus::Resolved { " [resolved]" } else { "" };
        let title = format!("{}{status}", item.title);
        self.put(rect.x + 2, row, &title, title_style, age_x.saturating_sub(rect.x + 3));
        self.put(age_x, row, &age, self.styles.quiet, width_of(&age));
        let mut x = rect.x + 2;
        if item.is_unread() {
            x = self.put(x, row + 1, "unread · ", self.styles.red, rect.right().saturating_sub(x));
        }
        let board_style = Style::new().fg(BAUHAUS_BLUE.color());
        x = self.put(x, row + 1, &item.board_id, board_style, rect.right().saturating_sub(x));
        let mut about = vec![item.author_id.clone(), replies(item.reply_count)];
        if item.unresolved_attachments > 0 {
            about.push(format!("{} open", item.unresolved_attachments));
        }
        if !item.tags.is_empty() {
            about.push(hashtags(&item.tags));
        }
        let about = format!(" · {}", about.join(" · "));
        self.put(x, row + 1, &about, self.styles.quiet, rect.right().saturating_sub(x));
    }

    /// Draws the rows of the open thread that fit in `rect`: its newest replies, unless the operator scrolled up.
    fn thread_window(&mut self, rect: Rect, detail: &BoardThreadDetail, model: &Model) -> usize {
        let (look, styles) = (self.look, self.styles);
        let mut measure = Canvas { buf: &mut *self.buf, area: Rect { height: 0, ..rect }, look, styles, shift: 0 };
        let rows = measure.board_thread(rect, detail, model.now).saturating_sub(rect.y);
        let overflow = rows.saturating_sub(rect.height);
        let back = u16::try_from(model.thread_back).unwrap_or(u16::MAX).min(overflow);
        let shift = overflow - back;
        let area = rect.intersection(self.area);
        let mut window = Canvas { buf: &mut *self.buf, area, look, styles, shift };
        window.board_thread(rect, detail, model.now);
        if shift > 0 {
            self.put(rect.right().saturating_sub(7), rect.y, "↑ older", self.styles.quiet, 7);
        }
        if back > 0 {
            self.put(rect.right().saturating_sub(7), rect.bottom().saturating_sub(1), "↓ newer", self.styles.quiet, 7);
        }
        usize::from(overflow)
    }

    /// Draws all of `detail` from `rect`'s top at its width, and returns the row after the last.
    fn board_thread(&mut self, rect: Rect, detail: &BoardThreadDetail, now: u64) -> u16 {
        let mut y = self.wrapped(rect.x, rect.y, &detail.title, self.styles.bold, rect.width);
        let meta = [detail.board_id.clone(), detail.author_id.clone(), hashtags(&detail.tags)]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        self.put(rect.x, y, &meta, self.styles.quiet, rect.width);
        y += 2;
        if !detail.body.is_empty() {
            y = self.wrapped(rect.x, y, &detail.body, self.styles.ink, rect.width) + 1;
        }
        for att in &detail.attachments {
            y = self.board_attachment(rect, y, att) + 1;
        }
        if detail.messages.is_empty() {
            return y;
        }
        let count = u32::try_from(detail.messages.len()).unwrap_or(u32::MAX);
        self.put(rect.x, y, &replies(count), self.styles.quiet, rect.width);
        y += 2;
        for (index, msg) in detail.messages.iter().enumerate() {
            if index > 0 {
                y += 1;
            }
            y = self.board_message(rect, y, msg, now);
        }
        y
    }

    /// Draws a reply's author and age, then its text under them, and returns the row after it.
    fn board_message(&mut self, rect: Rect, y: u16, msg: &BoardMessage, now: u64) -> u16 {
        let x = rect.x + if msg.parent_message_id.is_some() { 2 } else { 0 };
        let width = rect.right().saturating_sub(x);
        let author_style = match msg.speaker {
            BoardSpeaker::Operator => Style::new().fg(BAUHAUS_BLUE.color()).add_modifier(Modifier::BOLD),
            BoardSpeaker::Agent => self.styles.bold,
        };
        let end = self.put(x, y, &msg.author_id, author_style, width);
        self.put(
            end,
            y,
            &format!(" · {}", ago(now, msg.created_at)),
            self.styles.quiet,
            rect.right().saturating_sub(end),
        );
        self.wrapped(x + 2, y + 1, &msg.body, self.styles.ink, width.saturating_sub(2))
    }

    fn board_attachment(&mut self, rect: Rect, y: u16, att: &BoardAttachment) -> u16 {
        let mut row = y;
        let label_style = Style::new().fg(BAUHAUS_YELLOW.color()).add_modifier(Modifier::BOLD);
        match &att.payload {
            BoardAttachmentKind::Poll { question, options, recommendation, .. } => {
                self.put(rect.x, row, &format!("poll: {question}"), label_style, rect.width);
                row += 1;
                for (idx, opt) in options.iter().enumerate() {
                    let mark = if opt == recommendation { " (rec)" } else { "" };
                    let text = format!("  {} {opt}{mark}", idx + 1);
                    self.put(rect.x, row, &text, self.styles.ink, rect.width);
                    row += 1;
                }
            }
            BoardAttachmentKind::FileRequest { files } => {
                self.put(rect.x, row, "file_request:", label_style, rect.width);
                row += 1;
                for file in files {
                    self.put(rect.x, row, &format!("  {}: {}", file.path, file.reason), self.styles.ink, rect.width);
                    row += 1;
                    row = self.file_diff(rect, row, file.diff.as_deref());
                }
            }
            BoardAttachmentKind::SpecDraft { spec_id, repo, issue, revision, .. } => {
                let heading = format!("spec_draft: {repo} {issue} ({spec_id} rev {revision})");
                self.put(rect.x, row, &heading, label_style, rect.width);
                row += 1;
            }
            BoardAttachmentKind::Note { text, .. } => {
                row = self.wrapped(rect.x, row, &format!("note: {text}"), self.styles.ink, rect.width);
            }
        }
        if let Some(verdict) = &att.verdict {
            let text = match &verdict.choice {
                Some(choice) => format!("  resolved: {:?} ({choice})", verdict.verdict),
                None => format!("  resolved: {:?}", verdict.verdict),
            };
            self.put(rect.x, row, &text, self.styles.quiet, rect.width);
            row += 1;
        }
        row
    }

    fn config(&mut self, rect: Rect, model: &Model) {
        for (row, line) in (rect.y..rect.bottom()).zip(model.config.iter().skip(model.config_top)) {
            let style = match line.trim_start().chars().next() {
                Some('[') => self.styles.bold,
                Some('#') => self.styles.quiet,
                _ => self.styles.ink,
            };
            self.put(rect.x, row, line, style, rect.width);
        }
    }

    fn text_style(&self, tone: Tone) -> Style {
        match tone {
            Tone::Plain => self.styles.ink,
            Tone::Quiet => self.styles.quiet,
            Tone::Warning => self.styles.red,
        }
    }

    /// Draws a log line's time, verb, and `first` wrapped row of its text.
    fn log_line(&mut self, rect: Rect, row: u16, line: &LogLine, first: &str) {
        self.put(rect.x, row, &line.time, self.styles.quiet, 5);
        let text_style = self.text_style(line.tone);
        let verb_style = if line.tone == Tone::Quiet { text_style } else { text_style.add_modifier(Modifier::BOLD) };
        self.put(rect.x + 6, row, &line.verb, verb_style, 9);
        self.put(rect.x + LOG_TEXT, row, first, text_style, rect.width.saturating_sub(LOG_TEXT));
    }

    /// Draws a requested file's change under it, removed lines in red and added lines in blue, up to `DIFF_ROWS` lines.
    fn file_diff(&mut self, rect: Rect, y: u16, diff: Option<&[String]>) -> u16 {
        let (x, width) = (rect.x + 4, rect.width.saturating_sub(4));
        let Some(diff) = diff else {
            self.put(x, y, "carries no content, so an approval writes nothing", self.styles.quiet, width);
            return y + 1;
        };
        let mut row = y;
        for line in diff.iter().take(DIFF_ROWS) {
            let style = match line.chars().next() {
                Some('-') => self.styles.red,
                Some('+') => Style::new().fg(BAUHAUS_BLUE.color()),
                _ => self.styles.quiet,
            };
            self.put(x, row, line, style, width);
            row += 1;
        }
        if diff.len() > DIFF_ROWS {
            self.put(x, row, &format!("… {} more lines", diff.len() - DIFF_ROWS), self.styles.quiet, width);
            row += 1;
        }
        row
    }

    /// Draws `text` wrapped to `width`, keeping its own line breaks, and returns the row after it.
    fn wrapped(&mut self, x: u16, y: u16, text: &str, style: Style, width: u16) -> u16 {
        let mut row = y;
        for line in text.lines().flat_map(|line| wrap(line, usize::from(width))) {
            self.put(x, row, &line, style, width);
            row = row.saturating_add(1);
        }
        row
    }

    /// Draws the text being written under a rule named `label`, wrapped upward from the bottom line, showing the rows
    /// around the cursor.
    fn draft_prompt(&mut self, rect: Rect, label: &str, draft: &Draft) {
        let (lines, (cursor_row, cursor_column)) = draft.rows_and_cursor(usize::from(rect.width));
        let shown = lines.len().min(PROMPT_ROWS);
        // Show the last rows, or the rows from the cursor's when it is above them.
        let first = lines.len().saturating_sub(shown).min(cursor_row);
        let top = rect.y.saturating_sub(u16::try_from(shown - 1).unwrap_or(0));
        let rule = top.saturating_sub(1);
        let blank = " ".repeat(usize::from(rect.width));
        for row in rule..=rect.y {
            self.put(rect.x, row, &blank, self.styles.ink, rect.width);
        }
        let label_end = self.put(rect.x, rule, label, self.styles.bold, rect.width);
        let rest = rect.right().saturating_sub(label_end);
        self.put(label_end, rule, &"─".repeat(usize::from(rest)), self.styles.quiet, rest);
        for (row, line) in (top..).zip(lines.iter().skip(first).take(shown)) {
            self.put(rect.x, row, line, self.styles.ink, rect.width);
        }
        let row = top + u16::try_from(cursor_row - first).unwrap_or(0);
        let column = rect.x + u16::try_from(cursor_column).unwrap_or(0);
        let under = lines.get(cursor_row).and_then(|line| line.chars().nth(cursor_column)).unwrap_or(' ');
        self.put(column, row, &under.to_string(), self.styles.ink.add_modifier(Modifier::REVERSED), 1);
    }

    fn keys(&mut self, rect: Rect, model: &Model) {
        match &model.prompt {
            Prompt::Writing(draft) => {
                self.draft_prompt(rect, "reply ", draft);
                return;
            }
            Prompt::Denying(draft) => {
                self.draft_prompt(rect, "why deny ", draft);
                return;
            }
            Prompt::ConfirmQuit => {
                self.put(rect.x, rect.y, "quit egregore? press q to quit", self.styles.red, rect.width);
                return;
            }
            Prompt::Reminding { .. } => {
                let mut x = self.put(rect.x, rect.y, "remind", self.styles.ink, rect.width) + 2;
                for (key, what, _) in REMINDER_CHOICES {
                    x = self.key_hint(x, rect, &key.to_string(), what);
                }
                return;
            }
            Prompt::None => {}
        }
        if let Some(notice) = &model.notice {
            self.put(rect.x, rect.y, &notice.text, self.text_style(notice.tone), rect.width);
            return;
        }
        let mut x = rect.x;
        for (key, what) in hints(model) {
            x = self.key_hint(x, rect, key, what);
        }
    }

    /// Draws `key` and `what` it does at `x` on the bottom line, and returns where the next hint starts.
    fn key_hint(&mut self, x: u16, rect: Rect, key: &str, what: &str) -> u16 {
        let x = self.put(x, rect.y, key, self.styles.bold, rect.right().saturating_sub(x));
        self.put(x + 1, rect.y, what, self.styles.quiet, rect.right().saturating_sub(x + 1)) + 2
    }
}

/// Returns how many replies `count` is, in words.
fn replies(count: u32) -> String {
    match count {
        0 => "no replies".to_owned(),
        1 => "1 reply".to_owned(),
        _ => format!("{count} replies"),
    }
}

/// Returns how long before `now` the time `then` was, as `now`, `5m`, `3h`, or `2d`.
fn ago(now: u64, then: u64) -> String {
    match now.saturating_sub(then) {
        0..60 => "now".to_owned(),
        secs @ 60..3_600 => format!("{}m", secs / 60),
        secs @ 3_600..86_400 => format!("{}h", secs / 3_600),
        secs => format!("{}d", secs / 86_400),
    }
}

/// Returns `tags` as `#tag` words.
fn hashtags(tags: &[String]) -> String {
    tags.iter().map(|tag| format!("#{tag}")).collect::<Vec<_>>().join(" ")
}

fn width_of(text: &str) -> u16 {
    u16::try_from(text.chars().count()).unwrap_or(u16::MAX)
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        while word.len() > width {
            if !row.is_empty() {
                rows.push(std::mem::take(&mut row));
            }
            let rest = word.split_off(width);
            rows.push(word.into_iter().collect());
            word = rest;
        }
        let used = row.chars().count();
        if used > 0 && used + 1 + word.len() > width {
            rows.push(std::mem::take(&mut row));
        }
        if !row.is_empty() {
            row.push(' ');
        }
        row.extend(word);
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

fn pass_status(pass: &LastPass) -> String {
    let next = pass.next.as_deref().map(|at| format!(" · next pass {}", clock(at))).unwrap_or_default();
    format!("polling · last pass {}{next}", clock(&pass.ended))
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use super::{LogRow, Look, draw, log_rows};
    use crate::board::{
        BoardAttachment, BoardAttachmentKind, BoardFeedItem, BoardLinkWidget, BoardMessage, BoardRequestedFile,
        BoardSpeaker, BoardStatus, BoardThreadDetail, BoardUrgency, Panel,
    };
    use crate::composition::{Composition, Shown};
    use crate::geometry::Cell;
    use crate::log::{LogLine, Tone};
    use crate::model::{Agents, LastPass, Model, Snapshot, Update, UsageLimit, UsageLimits};
    use egregore_contracts::{AgentCounts, DaemonPollingState};
    use egregore_style::palette::{
        BAUHAUS_BLUE, BAUHAUS_RED, BAUHAUS_YELLOW, CONCRETE, Mode, ModeChoice, Rgb, WORKSHOP_GOLD,
    };
    use egregore_style::probe::Images;
    use ratatui::style::Modifier;

    fn running_model(agents: usize) -> Model {
        let mut model = Model::new();
        model.start_running("2026-12-13T16:40:00-06:00");
        model.update(Update::Snapshot(Snapshot {
            feed: vec![BoardFeedItem {
                tags: Vec::new(),
                id: "thr-1".to_owned(),
                board_id: "acme-app".to_owned(),
                author_id: "servitor-1".to_owned(),
                title: "Approve Cargo.toml".to_owned(),
                status: BoardStatus::Open,
                urgency: BoardUrgency::Blocking,
                reply_count: 2,
                unresolved_attachments: 1,
                last_activity_at: 100,
                score: 50.0,
                read_at: 0,
            }],
            agents: Agents::from_counts(&AgentCounts {
                working: agents,
                aeon: "t17r".to_owned(),
                ..AgentCounts::default()
            }),
            polling: DaemonPollingState::Polling,
            limits: UsageLimits::default(),
            now: 3_000,
            time: "2026-12-13T16:42:00-06:00".to_owned(),
        }));
        model.update(Update::Log(LogLine::step("merged", "egregore #1", "16:43", Tone::Plain)));
        model
    }

    fn text(buf: &Buffer) -> String {
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_owned()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Returns each log row as its text, a continuation row with a leading `+`, and a gap as `gap`.
    fn row_texts(rows: &[LogRow<'_>]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                LogRow::First(_, text) => text.clone(),
                LogRow::Rest(_, text) => format!("+{text}"),
                LogRow::Gap => "gap".to_owned(),
            })
            .collect()
    }

    fn logged(lines: &[(&str, &str)]) -> Model {
        let mut model = Model::new();
        for (verb, text) in lines {
            model.update(Update::Log(LogLine::step(verb, text, "16:43", Tone::Plain)));
        }
        model
    }

    #[test]
    fn a_gap_left_by_a_wrapped_line_above_the_window_stays_at_its_top() {
        // Setup
        let model = logged(&[("merged", "aaaa bbbb cccc"), ("merged", "b"), ("merged", "c")]);

        // Execute
        let by_height: Vec<Vec<String>> = [2, 3, 4, 10].map(|height| row_texts(&log_rows(&model, 8, height))).into();

        // Assert
        assert_eq!(by_height[0], ["b", "c"]);
        assert_eq!(by_height[1], ["gap", "b", "c"], "the line above wrapped, so a gap still opens over b");
        assert_eq!(by_height[2], ["+cccc", "gap", "b", "c"]);
        assert_eq!(by_height[3], ["aaaa", "+bbbb", "+cccc", "gap", "b", "c"], "no gap opens above the oldest line");
    }

    /// Draws the main screen of `model` with no images, and returns its rows without trailing spaces.
    fn screen(model: &Model) -> Vec<String> {
        let area = Rect::new(0, 0, 100, 40);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::No, band: Shown::No };
        let _drawn = draw(model, &look, &composition, &BoardLinkWidget, area, &mut buf);
        text(&buf).lines().map(|row| row.trim_end().to_owned()).collect()
    }

    fn row_of(rows: &[String], words: &str) -> usize {
        rows.iter().position(|row| row.contains(words)).unwrap_or_else(|| panic!("no {words:?} in {rows:#?}"))
    }

    #[test]
    fn the_queue_the_last_pass_left_stands_above_the_log_with_a_row_between() {
        // Setup
        let mut model = running_model(1);
        let before = screen(&model);

        // Execute
        model.update(Update::PassEnded(LastPass {
            ended: "2026-12-13T16:42:00-06:00".to_owned(),
            next: Some("2026-12-13T16:47:00-06:00".to_owned()),
            queue: vec!["#7 waits for a slot.".to_owned(), "PR 9 waits for CI.".to_owned()],
        }));
        let after = screen(&model);

        // Assert
        assert!(before.iter().any(|row| row.trim() == "polling"), "{before:#?}");
        assert!(after.iter().any(|row| row.trim() == "polling · last pass 16:42 · next pass 16:47"), "{after:#?}");
        let (first, second) = (row_of(&after, "#7 waits for a slot."), row_of(&after, "PR 9 waits for CI."));
        let log = row_of(&after, "egregore #1");
        assert_eq!((second, log), (first + 1, first + 3));
        assert_eq!(first, row_of(&before, "egregore #1"), "without a queue the log starts at the top");
    }

    #[test]
    fn a_long_queue_takes_a_third_of_the_log_and_the_log_the_rest() {
        // Setup
        let mut model = running_model(1);
        for n in 0..60 {
            model.update(Update::Log(LogLine::step("merged", &format!("line {n}."), "16:43", Tone::Plain)));
        }
        let rows_of = |rows: &[String], word: &str| rows.iter().filter(|row| row.contains(word)).count();
        let alone = rows_of(&screen(&model), "line ");

        // Execute
        let queue = (0..60).map(|n| format!("queued {n}.")).collect();
        model.update(Update::PassEnded(LastPass { ended: "2026-12-13T16:42:00-06:00".to_owned(), next: None, queue }));
        let rows = screen(&model);

        // Assert
        let queued = rows_of(&rows, "queued ");
        assert_eq!(queued, alone / 3);
        assert_eq!(rows_of(&rows, "line "), alone - queued - 1);
        assert!(rows.iter().any(|row| row.contains("line 59.")), "the newest line stays in view: {rows:#?}");
    }

    fn limits(no_agents_until: Option<&str>, reached: &[(&str, &str)]) -> UsageLimits {
        UsageLimits {
            no_agents_until: no_agents_until.map(str::to_owned),
            reached: reached
                .iter()
                .map(|(name, until)| UsageLimit { name: (*name).to_owned(), until: (*until).to_owned() })
                .collect(),
        }
    }

    /// Draws `model` in a pane of `cols` by `rows` and returns its text.
    fn drawn(model: &Model, cols: u16, rows: u16) -> String {
        let area = Rect::new(0, 0, cols, rows);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::No, band: Shown::No };
        let _drawn = draw(model, &look, &composition, &BoardLinkWidget, area, &mut buf);
        text(&buf)
    }

    #[test]
    fn limits_share_rows_that_break_only_between_them_unless_one_alone_is_too_wide() {
        // Setup
        let two = limits(Some("22:20"), &[("claude", "22:20"), ("pi", "23:05")]);
        let model = limits(None, &[("claude/fable", "22:20")]);

        // Execute
        let (exact, narrow) = (super::limit_rows(&two, 65), super::limit_rows(&two, 64));
        let (named, wrapped) = (super::limit_rows(&model, 39), super::limit_rows(&model, 30));
        let none = super::limit_rows(&UsageLimits::default(), 40);

        // Assert
        let stop = "no agents can start until 22:20";
        let (claude, pi) = ("claude at usage limit until 22:20", "pi at usage limit until 23:05");
        assert_eq!(exact, [stop.to_owned(), format!("{claude} · {pi}")]);
        assert_eq!(narrow, [stop, claude, pi]);
        assert_eq!(named, ["claude/fable at usage limit until 22:20"]);
        assert_eq!(wrapped, ["claude/fable at usage limit", "until 22:20"]);
        assert!(none.is_empty(), "{none:?}");
    }

    #[test]
    fn limits_stay_above_the_log_while_paused_scrolled_back_or_compact_and_go_with_the_next_snapshot() {
        // Setup
        let mut model = running_model(1);
        for _ in 0..80 {
            model.update(Update::Log(LogLine::step("merged", "filler", "16:43", Tone::Plain)));
        }
        model.limits = limits(Some("22:20"), &[("claude", "22:20"), ("aeon", "22:30")]);
        model.polling = DaemonPollingState::Paused;
        model.log_back = 40;
        let expected =
            ["no agents can start until 22:20", "claude at usage limit until 22:20", "aeon at usage limit until 22:30"];

        // Execute
        let shown = [(143, 76), (180, 40), (50, 20)].map(|(cols, rows)| drawn(&model, cols, rows));
        model.update(Update::Snapshot(Snapshot {
            feed: Vec::new(),
            agents: Agents::default(),
            polling: DaemonPollingState::Paused,
            limits: UsageLimits::default(),
            now: 3_002,
            time: "2026-12-22T22:30:00-06:00".to_owned(),
        }));
        let after = drawn(&model, 143, 76);

        // Assert
        for screen in &shown {
            assert!(expected.iter().all(|limit| screen.contains(limit)), "{screen}");
            assert!(screen.contains("paused") && screen.contains("filler"), "{screen}");
        }
        assert!(!after.contains("usage limit") && !after.contains("no agents"), "{after}");
    }

    #[test]
    fn the_log_starts_a_blank_row_under_the_limits_and_gives_way_to_them() {
        // Setup
        let mut model = running_model(1);
        model.limits = limits(Some("22:20"), &[("claude", "22:20")]);
        let area = Rect::new(0, 0, 40, 6);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let styles = super::TextStyles::of(Mode::Day);
        let mut canvas = super::Canvas { buf: &mut buf, area, look, styles, shift: 0 };

        // Execute
        let roomy = canvas.usage_limits(Rect::new(2, 1, 38, 5), &model);
        let tight = canvas.usage_limits(Rect::new(2, 1, 38, 2), &model);
        model.limits = UsageLimits::default();
        let whole = canvas.usage_limits(Rect::new(2, 1, 38, 5), &model);

        // Assert
        assert_eq!(roomy, Rect::new(2, 4, 38, 2));
        assert_eq!(tight, Rect::new(2, 3, 38, 0));
        assert_eq!(whole, Rect::new(2, 1, 38, 5));
        assert_eq!(buf[(2, 1)].fg, BAUHAUS_RED.color());
    }

    #[test]
    fn the_status_line_waits_for_a_limit_only_while_polling_with_no_agent_able_to_start() {
        // Setup
        let mut model = running_model(1);
        model.last_pass = Some(LastPass {
            ended: "2026-12-22T22:15:00-06:00".to_owned(),
            next: Some("2026-12-22T22:20:00-06:00".to_owned()),
            queue: Vec::new(),
        });
        let states = [
            (DaemonPollingState::Polling, limits(Some("22:20"), &[])),
            (DaemonPollingState::Polling, limits(None, &[("claude", "22:20")])),
            (DaemonPollingState::Paused, limits(Some("22:20"), &[])),
        ];

        // Execute
        let lines = states.map(|(polling, limits)| {
            (model.polling, model.limits) = (polling, limits);
            drawn(&model, 143, 76).lines().nth(2).map(|line| line.trim().to_owned())
        });

        // Assert
        let expected = ["waiting for a usage limit to reset", "polling · last pass 22:15 · next pass 22:20", "paused"];
        assert_eq!(lines, expected.map(|line| Some(line.to_owned())));
    }

    #[test]
    fn a_stopped_daemon_counts_the_agents_still_ending_their_turns() {
        // Setup
        let mut model = running_model(2);
        model.polling = DaemonPollingState::Stopped;

        // Execute
        let lines = [2, 0].map(|stopping| {
            model.agents.stopping = stopping;
            drawn(&model, 143, 76).lines().nth(2).map(|line| line.trim().to_owned())
        });

        // Assert
        assert_eq!(lines, ["stopping · 2 left", "stopped"].map(|line| Some(line.to_owned())));
    }

    #[test]
    fn a_look_takes_the_chosen_mode_and_auto_follows_the_background() {
        // Setup
        let look = Look { mode: Mode::Day, images: Images::Kitty, cell: Cell::ASSUMED };
        let dark = Some(Rgb(0x10, 0x10, 0x10));

        // Execute
        let modes = [ModeChoice::Night, ModeChoice::Day, ModeChoice::Auto].map(|choice| look.in_mode(choice, dark));

        // Assert
        assert_eq!(modes, [Look { mode: Mode::Night, ..look }, look, Look { mode: Mode::Night, ..look }]);
        assert_eq!(look.in_mode(ModeChoice::Auto, None), look);
    }

    #[test]
    fn default_slot_widget_shows_clickable_board_link_and_counts() {
        // Setup
        let model = running_model(12);
        let widget = BoardLinkWidget;
        let area = Rect::new(0, 0, 143, 76);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::Kitty, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::Yes, band: Shown::Yes };

        // Execute
        let drawn = draw(&model, &look, &composition, &widget, area, &mut buf);
        let shown = text(&buf);

        // Assert
        let link = drawn.board_link.expect("link");
        assert_eq!(drawn.shows, Shown::Yes);
        let chip = &buf[(link.x + 1, link.y)];
        assert!(shown.contains(" board  1 unread"), "{shown}");
        assert_eq!((chip.symbol(), chip.bg), ("b", BAUHAUS_RED.color()));
        assert!(shown.contains("12 working"), "{shown}");
        assert!(shown.contains("the aeon is watching") && !shown.contains("t17r"), "{shown}");
    }

    #[test]
    fn the_slot_says_no_aeon_found_once_the_aeon_has_closed() {
        // Setup
        let mut model = running_model(0);
        let area = Rect::new(0, 0, 143, 76);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::Kitty, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::Yes, band: Shown::Yes };

        // Execute
        model.update(Update::Snapshot(Snapshot {
            feed: Vec::new(),
            agents: Agents::from_counts(&AgentCounts::default()),
            polling: DaemonPollingState::Polling,
            limits: UsageLimits::default(),
            now: 3_002,
            time: "2026-12-13T16:42:02-06:00".to_owned(),
        }));
        let _drawn = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut buf);
        let shown = text(&buf);

        // Assert
        assert!(shown.contains("no aeon found"), "{shown}");
        assert!(!shown.contains("the aeon is watching"), "{shown}");
    }

    #[test]
    fn board_panel_renders_ranked_feed_items() {
        // Setup
        let mut model = running_model(1);
        model.panel = Panel::Board;
        let widget = BoardLinkWidget;
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::No, band: Shown::No };

        // Execute
        let _drawn = draw(&model, &look, &composition, &widget, area, &mut buf);
        let shown = text(&buf);

        // Assert
        assert!(shown.contains("Approve Cargo.toml"), "{shown}");
        assert!(shown.contains("acme-app"), "{shown}");
        assert!(buf.content().iter().any(|c| c.bg == BAUHAUS_YELLOW.color() || c.fg == BAUHAUS_YELLOW.color()));
    }

    #[test]
    fn the_board_marks_threads_with_activity_since_the_operator_read_them() {
        // Setup
        let mut model = running_model(1);
        model.panel = Panel::Board;
        let mut read = model.feed[0].clone();
        read.id = "thr-2".to_owned();
        read.title = "Already read".to_owned();
        read.read_at = read.last_activity_at;
        model.feed.push(read);
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::No, band: Shown::No };

        // Execute
        let _drawn = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut buf);
        let shown = text(&buf);

        // Assert
        let lines: Vec<&str> = shown.lines().collect();
        let marked: Vec<bool> = ["Approve Cargo.toml", "Already read"]
            .iter()
            .map(|title| {
                let row = lines.iter().position(|line| line.contains(title));
                row.and_then(|row| lines.get(row + 1)).is_some_and(|under| under.contains("unread ·"))
            })
            .collect();
        assert_eq!(marked, [true, false], "{shown}");
        assert!(shown.contains(" board  1 unread"), "{shown}");
    }

    #[test]
    fn an_open_thread_shows_its_newest_replies_and_scrolls_back_to_its_oldest() {
        // Setup
        let mut model = running_model(1);
        model.panel = Panel::Board;
        let messages = (1..=30)
            .map(|n| BoardMessage {
                id: format!("msg-{n}"),
                parent_message_id: None,
                author_id: "xarillian".to_owned(),
                speaker: BoardSpeaker::Operator,
                body: format!("reply number {n}"),
                created_at: 0,
            })
            .collect();
        model.open_thread = Some(BoardThreadDetail {
            tags: Vec::new(),
            id: "thr-1".to_owned(),
            board_id: "general".to_owned(),
            author_id: "aeon".to_owned(),
            title: "Hello".to_owned(),
            body: String::new(),
            status: BoardStatus::Open,
            urgency: BoardUrgency::Normal,
            last_activity_at: 0,
            messages,
            attachments: Vec::new(),
        });
        let area = Rect::new(0, 0, 100, 30);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::No, band: Shown::No };
        let (mut newest, mut oldest) = (Buffer::empty(area), Buffer::empty(area));

        // Execute
        let drawn = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut newest);
        model.thread_back = drawn.thread_overflow;
        let _drawn = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut oldest);

        // Assert
        let (newest, oldest) = (text(&newest), text(&oldest));
        assert!(newest.contains("reply number 30") && !newest.contains("reply number 1 "), "{newest}");
        assert!(newest.contains("↑ older"), "{newest}");
        assert!(
            oldest.contains("Hello") && oldest.contains("30 replies") && oldest.contains("reply number 1 "),
            "{oldest}"
        );
        assert!(!oldest.contains("reply number 30"), "{oldest}");
    }

    #[test]
    fn a_long_reply_clears_the_thread_under_it() {
        // Setup
        let mut model = running_model(1);
        model.panel = Panel::Board;
        model.open_thread = Some(BoardThreadDetail {
            tags: Vec::new(),
            id: "thr-1".to_owned(),
            board_id: "general".to_owned(),
            author_id: "aeon".to_owned(),
            title: "Hello".to_owned(),
            body: "x".repeat(2_000),
            status: BoardStatus::Open,
            urgency: BoardUrgency::Normal,
            last_activity_at: 0,
            messages: Vec::new(),
            attachments: Vec::new(),
        });
        model.prompt = crate::model::Prompt::Writing(crate::draft::Draft::from("word ".repeat(40).as_str()));
        let area = Rect::new(0, 0, 60, 30);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::No, band: Shown::No };

        // Execute
        let _drawn = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut buf);

        // Assert
        let shown = text(&buf);
        let rows: Vec<&str> = shown.lines().collect();
        let rule = rows.iter().position(|row| row.contains("reply ─")).expect("rule");
        assert!(rows[rule..].iter().all(|row| !row.contains('x')), "{shown}");
        assert!(rows[rule - 3..rule].iter().any(|row| row.contains('x')), "the thread ends above the reply: {shown}");
        assert!(rows[rule + 1].trim_start().starts_with("word word"), "{shown}");
    }

    #[test]
    fn layout_switches_between_wide_normal_stacked_and_compact_by_terminal_size() {
        // Setup
        let look = Look { mode: Mode::Day, images: Images::Kitty, cell: Cell::ASSUMED };

        // Execute
        let wide = super::Layout::of(&look, 180, 40);
        let normal = super::Layout::of(&look, 143, 56);
        let compact = super::Layout::of(&look, 50, 14);
        let explicit_compact = super::Layout::compact(60, 20);

        // Assert
        assert_eq!(wide.fit, super::Fit::Composition);
        assert!(wide.slot.x > wide.main.x + wide.main.width);
        assert!(wide.main.width >= 40 && wide.main.width <= 96);
        assert_eq!(normal.fit, super::Fit::Composition);
        assert_eq!(normal.slot.x, 3);
        assert_eq!(normal.slot.y, 4);
        assert_eq!(compact.fit, super::Fit::Compact);
        assert_eq!(compact.main.x, 2);
        assert_eq!(explicit_compact.keys.y, 19);
        assert_eq!(explicit_compact.keys.width, 56);
    }

    #[test]
    fn the_reminder_prompt_fits_the_columns_the_key_hints_get() {
        // Setup
        let mut model = running_model(2);
        model.prompt = super::Prompt::Reminding { thread_id: "thr-1".to_owned(), board_id: "acme".to_owned() };
        let area = Rect::new(0, 0, 100, 30);
        let look = Look { mode: Mode::Night, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Night, rule: Shown::No, band: Shown::No };
        let mut buffer = Buffer::empty(area);

        // Execute
        draw(&model, &look, &composition, &BoardLinkWidget, area, &mut buffer);

        // Assert
        let prompt = "remind  1 in an hour  2 tomorrow  3 on a change";
        assert!(text(&buffer).contains(prompt), "{}", text(&buffer));
        assert!(prompt.len() <= usize::from(super::HINTS_WIDTH));
    }

    #[test]
    fn draw_renders_config_screen_confirm_stop_and_writing_prompts() {
        // Setup
        let mut model = running_model(2);
        model.screen = super::Screen::Config;
        model.config = vec!["poll = \"30s\"".to_owned()];
        let area = Rect::new(0, 0, 100, 30);
        let look = Look { mode: Mode::Night, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Night, rule: Shown::No, band: Shown::No };

        // Execute
        let mut buf_cfg = Buffer::empty(area);
        let _drawn_cfg = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut buf_cfg);
        let cfg_text = text(&buf_cfg);

        model.screen = super::Screen::Main;
        model.prompt = super::Prompt::ConfirmQuit;
        let mut buf_stop = Buffer::empty(area);
        let _drawn_stop = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut buf_stop);
        let stop_text = text(&buf_stop);

        model.prompt = super::Prompt::Writing(crate::draft::Draft::from("hello world"));
        let mut buf_write = Buffer::empty(area);
        let _drawn_write = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut buf_write);
        let write_text = text(&buf_write);

        // Assert
        assert!(cfg_text.contains("poll = \"30s\""), "{cfg_text}");
        assert!(stop_text.contains("quit egregore? press q to quit"), "{stop_text}");
        assert!(write_text.contains("hello world"), "{write_text}");
    }

    /// Draws the board panel of `model` into a 44-by-`height` buffer, at x 2, and returns each row without trailing
    /// spaces, with the buffer and what `board` returned.
    fn board_rows(model: &Model, height: u16) -> (Vec<String>, Buffer, usize) {
        let area = Rect::new(0, 0, 44, height);
        let mut buf = Buffer::empty(area);
        let mode = Mode::Day;
        let look = Look { mode, images: Images::TextOnly, cell: Cell::ASSUMED };
        let mut canvas = super::Canvas { buf: &mut buf, area, look, styles: super::TextStyles::of(mode), shift: 0 };
        let overflow = canvas.board(Rect::new(2, 0, 40, height), model);
        let rows = text(&buf).lines().map(|row| row.trim_end().to_owned()).collect();
        (rows, buf, overflow)
    }

    fn feed_item(id: &str, title: &str, urgency: BoardUrgency, last_activity_at: u64) -> BoardFeedItem {
        BoardFeedItem {
            id: id.to_owned(),
            board_id: "acme".to_owned(),
            author_id: "ldthmrgp".to_owned(),
            title: title.to_owned(),
            status: BoardStatus::Open,
            urgency,
            reply_count: 0,
            unresolved_attachments: 0,
            tags: Vec::new(),
            last_activity_at,
            score: 1.0,
            read_at: last_activity_at,
        }
    }

    fn message(id: &str, author: &str, speaker: BoardSpeaker, body: &str, created_at: u64) -> BoardMessage {
        BoardMessage {
            id: id.to_owned(),
            parent_message_id: None,
            author_id: author.to_owned(),
            speaker,
            body: body.to_owned(),
            created_at,
        }
    }

    fn conversation() -> BoardThreadDetail {
        let mut nested = message("msg-2", "xarillian", BoardSpeaker::Operator, "second reply that wraps here", 400);
        nested.parent_message_id = Some("msg-1".to_owned());
        BoardThreadDetail {
            tags: vec!["ci".to_owned()],
            id: "thr-1".to_owned(),
            board_id: "acme".to_owned(),
            author_id: "aeon".to_owned(),
            title: "Hello world".to_owned(),
            body: "line one\nline two".to_owned(),
            status: BoardStatus::Open,
            urgency: BoardUrgency::Normal,
            last_activity_at: 400,
            messages: vec![message("msg-1", "ldthmrgp", BoardSpeaker::Agent, "first", 340), nested],
            attachments: Vec::new(),
        }
    }

    #[test]
    fn the_feed_shows_each_thread_on_two_rows_and_keeps_the_selected_one_in_view() {
        // Setup
        let mut model = running_model(1);
        model.now = 400 + 3 * 86_400;
        let mut fresh = feed_item("thr-a", "Bump ureq", BoardUrgency::Normal, model.now - 300);
        (fresh.read_at, fresh.reply_count, fresh.tags) = (0, 1, vec!["ci".to_owned()]);
        let mut resolved = feed_item("thr-b", "Approve Cargo.toml", BoardUrgency::Urgent, 400 + 86_400);
        (resolved.status, resolved.unresolved_attachments) = (BoardStatus::Resolved, 2);
        let mut old = feed_item("thr-c", "Old", BoardUrgency::Blocking, 400);
        old.reply_count = 3;
        model.feed = vec![fresh, resolved, old];
        model.selected = 2;

        // Execute
        let (all, buf, overflow) = board_rows(&model, 9);
        let (scrolled, _, _) = board_rows(&model, 6);

        // Assert
        assert_eq!(
            all,
            [
                "  board",
                "",
                "  · Bump ureq                           5m",
                "    unread · acme · ldthmrgp · 1 reply · …",
                "  ! Approve Cargo.toml [resolved]       2d",
                "    acme · ldthmrgp · no replies · 2 open",
                " ▌● Old                                 3d",
                " ▌  acme · ldthmrgp · 3 replies",
                "",
            ]
        );
        assert_eq!(scrolled[2..], all[4..8]);
        assert_eq!(overflow, 0);
        let fg = |x: u16, y: u16| buf[(x, y)].fg;
        assert_eq!((fg(1, 6), fg(1, 7)), (WORKSHOP_GOLD.color(), WORKSHOP_GOLD.color()));
        assert_eq!((fg(2, 2), fg(2, 4), fg(2, 6)), (CONCRETE.color(), BAUHAUS_RED.color(), BAUHAUS_YELLOW.color()));
        let bold = |y: u16| buf[(4, y)].modifier.contains(Modifier::BOLD);
        assert_eq!((bold(2), bold(4), bold(6)), (true, false, true));
    }

    #[test]
    fn an_open_thread_scrolls_by_rows_and_marks_what_is_out_of_view() {
        // Setup
        let mut model = running_model(1);
        model.now = 400;
        model.open_thread = Some(conversation());

        // Execute
        let (tall, buf, tall_overflow) = board_rows(&model, 18);
        let (newest, _, overflow) = board_rows(&model, 6);
        model.thread_back = 2;
        let (middle, _, _) = board_rows(&model, 6);

        // Assert
        assert_eq!(
            tall[..14],
            [
                "  Hello world",
                "  acme · aeon · #ci",
                "",
                "  line one",
                "  line two",
                "",
                "  2 replies",
                "",
                "  ldthmrgp · 1m",
                "    first",
                "",
                "    xarillian · now",
                "      second reply that wraps here",
                "",
            ]
        );
        assert_eq!((tall_overflow, overflow), (0, 7));
        assert_eq!(
            newest,
            [
                "                                   ↑ older",
                "  ldthmrgp · 1m",
                "    first",
                "",
                "    xarillian · now",
                "      second reply that wraps here",
            ]
        );
        assert_eq!(
            middle,
            [
                "                                   ↑ older",
                "  2 replies",
                "",
                "  ldthmrgp · 1m",
                "    first",
                "                                   ↓ newer",
            ]
        );
        assert_eq!(buf[(4, 11)].fg, BAUHAUS_BLUE.color());
        assert!(buf[(2, 8)].modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn a_board_with_no_room_draws_nothing() {
        // Setup
        let mut model = running_model(1);
        model.open_thread = Some(conversation());
        let area = Rect::new(0, 0, 10, 10);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let mut canvas =
            super::Canvas { buf: &mut buf, area, look, styles: super::TextStyles::of(Mode::Day), shift: 0 };

        // Execute
        let overflows = [canvas.board(Rect::new(0, 0, 0, 10), &model), canvas.board(Rect::new(0, 0, 10, 0), &model)];

        // Assert
        assert_eq!(overflows, [0, 0]);
        assert!(text(&buf).trim().is_empty());
    }

    #[test]
    fn text_put_outside_a_canvas_is_dropped() {
        // Setup
        let area = Rect::new(0, 0, 10, 6);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let styles = super::TextStyles::of(Mode::Day);
        let mut canvas = super::Canvas { buf: &mut buf, area: Rect::new(0, 2, 10, 2), look, styles, shift: 0 };

        // Execute
        for row in 0..6 {
            canvas.put(0, row, "x", styles.ink, 1);
        }

        // Assert
        assert_eq!(text(&buf).lines().map(str::trim).collect::<Vec<_>>(), ["", "", "x", "x", "", ""]);
    }

    #[test]
    fn the_board_chip_counts_unread_in_red_and_stays_inside_its_rect() {
        // Setup
        let area = Rect::new(0, 0, 30, 6);
        let ctx = |unread_posts| crate::board::SlotContext {
            unread_posts,
            working_agents: 0,
            waiting_agents: 0,
            archons_active: 0,
            archons_total: 0,
            aeon: "aeon",
            mode: Mode::Day,
        };
        let (mut none, mut some) = (Buffer::empty(area), Buffer::empty(area));

        // Execute
        crate::board::SlotWidget::render(&BoardLinkWidget, Rect::new(0, 0, 30, 3), &ctx(0), &mut none);
        crate::board::SlotWidget::render(&BoardLinkWidget, Rect::new(0, 0, 30, 3), &ctx(1), &mut some);

        // Assert
        assert_eq!((none[(8, 0)].symbol(), some[(8, 0)].symbol()), ("0", "1"));
        assert_ne!(none[(8, 0)].fg, BAUHAUS_RED.color());
        assert_eq!(some[(8, 0)].fg, BAUHAUS_RED.color());
        assert!(text(&some).lines().skip(3).all(|row| row.trim().is_empty()), "{}", text(&some));
    }

    #[test]
    fn the_board_widget_shows_archon_counts_only_when_registered() {
        // Setup
        let area = Rect::new(0, 0, 50, 4);
        let with_archons = crate::board::SlotContext {
            unread_posts: 0,
            working_agents: 1,
            waiting_agents: 0,
            archons_active: 1,
            archons_total: 2,
            aeon: "aeon",
            mode: Mode::Day,
        };
        let without_archons = crate::board::SlotContext { archons_active: 0, archons_total: 0, ..with_archons };
        let (mut shown, mut hidden) = (Buffer::empty(area), Buffer::empty(area));

        // Execute
        crate::board::SlotWidget::render(&BoardLinkWidget, area, &with_archons, &mut shown);
        crate::board::SlotWidget::render(&BoardLinkWidget, area, &without_archons, &mut hidden);

        // Assert
        let shown_text = text(&shown);
        let hidden_text = text(&hidden);
        assert!(shown_text.contains("1/2 archons"), "{shown_text}");
        assert!(!hidden_text.contains("archons"), "{hidden_text}");
    }

    #[test]
    fn replies_and_ages_read_as_words() {
        // Execute
        let counts = [0, 1, 2].map(super::replies);
        let ages = [0, 59, 60, 3_599, 3_600, 86_399, 86_400].map(|secs| super::ago(100_000, 100_000 - secs));

        // Assert
        assert_eq!(counts, ["no replies", "1 reply", "2 replies"]);
        assert_eq!(ages, ["now", "now", "1m", "59m", "1h", "23h", "1d"]);
    }

    #[test]
    fn the_thread_ends_a_row_above_the_reply_rule() {
        // Setup
        let mut model = running_model(1);
        let (main, keys) = (Rect::new(2, 10, 50, 20), Rect::new(2, 31, 50, 1));
        model.prompt = crate::model::Prompt::Writing(crate::draft::Draft::from("short"));

        // Execute
        let writing = super::above_prompt(main, keys, &model);
        model.prompt = crate::model::Prompt::None;
        let idle = super::above_prompt(main, keys, &model);

        // Assert
        assert_eq!((writing, idle), (Rect::new(2, 10, 50, 19), main));
    }

    #[test]
    fn the_reply_box_shows_the_rows_around_the_cursor_and_marks_it() {
        // Setup
        let mut model = running_model(1);
        let mut draft = crate::draft::Draft::from("aaaa bbbb cccc dddd eeee ffff gggg hhhh");
        draft.move_caret(crate::draft::Caret::Home, 5);
        draft.move_caret(crate::draft::Caret::Right, 5);
        model.prompt = crate::model::Prompt::Writing(draft);
        let area = Rect::new(0, 0, 7, 10);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let mut canvas =
            super::Canvas { buf: &mut buf, area, look, styles: super::TextStyles::of(Mode::Day), shift: 0 };

        // Execute
        canvas.keys(Rect::new(1, 9, 5, 1), &model);

        // Assert
        let rows: Vec<String> = text(&buf).lines().map(|row| row.trim_end().to_owned()).collect();
        assert_eq!(rows, ["", "", "", " repl…", " aaaa", " bbbb", " cccc", " dddd", " eeee", " ffff"]);
        assert!(buf[(2, 4)].modifier.contains(Modifier::REVERSED));
        assert!(!buf[(1, 4)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn a_thread_shows_its_tags_in_the_feed_and_when_opened() {
        // Setup
        let mut model = running_model(1);
        model.panel = Panel::Board;
        let tags = vec!["approval".to_owned(), "ci".to_owned()];
        model.feed[0].tags.clone_from(&tags);
        let area = Rect::new(0, 0, 120, 30);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::No, band: Shown::No };
        let mut feed = Buffer::empty(area);
        let mut opened = Buffer::empty(area);

        // Execute
        let _drawn = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut feed);
        model.open_thread = Some(BoardThreadDetail {
            tags,
            id: "thr-1".to_owned(),
            board_id: "acme-app".to_owned(),
            author_id: "ldthmrgp".to_owned(),
            title: "Approve Cargo.toml".to_owned(),
            body: String::new(),
            status: BoardStatus::Open,
            urgency: BoardUrgency::Normal,
            last_activity_at: 0,
            messages: Vec::new(),
            attachments: Vec::new(),
        });
        let _drawn = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut opened);

        // Assert
        assert!(text(&feed).contains("2 replies · 1 open · #approval #ci"), "{}", text(&feed));
        assert!(text(&opened).contains("acme-app · ldthmrgp · #approval #ci"), "{}", text(&opened));
    }

    #[test]
    fn a_file_request_shows_the_exact_change_the_operator_approves() {
        // Setup
        let mut model = running_model(1);
        model.panel = Panel::Board;
        let file = |path: &str, diff: Option<Vec<String>>| BoardRequestedFile {
            path: path.to_owned(),
            reason: "allow".to_owned(),
            diff,
        };
        let change = vec!["@@ line 2".to_owned(), "-unwrap = \"deny\"".to_owned(), "+unwrap = \"warn\"".to_owned()];
        model.open_thread = Some(BoardThreadDetail {
            tags: Vec::new(),
            id: "thr-1".to_owned(),
            board_id: "acme-app".to_owned(),
            author_id: "ldthmrgp".to_owned(),
            title: "Relax unwrap".to_owned(),
            body: String::new(),
            status: BoardStatus::Open,
            urgency: BoardUrgency::Normal,
            last_activity_at: 0,
            messages: Vec::new(),
            attachments: vec![BoardAttachment {
                id: "att-1".to_owned(),
                payload: BoardAttachmentKind::FileRequest {
                    files: vec![file("clippy.toml", Some(change)), file("old.toml", None)],
                },
                verdict: None,
            }],
        });
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::No, band: Shown::No };

        // Execute
        let _drawn = draw(&model, &look, &composition, &BoardLinkWidget, area, &mut buf);
        let shown = text(&buf);

        // Assert
        assert!(shown.contains("-unwrap = \"deny\""), "{shown}");
        assert!(shown.contains("+unwrap = \"warn\""), "{shown}");
        assert!(shown.contains("carries no content, so an approval writes nothing"), "{shown}");
    }
}
