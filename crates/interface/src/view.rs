//! Draws the model into the terminal's cells: the head, the startup steps or the queue, the log, and the keys.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use crate::composition::{Composition, Shown};
use crate::geometry::{Areas, Cell, Geometry};
use crate::keys::{HINTS_WIDTH, hints};
use crate::log::{LogLine, Tone};
use crate::model::{Model, Phase, Prompt, Screen, StepState};
use crate::palette::{
    BAUHAUS_BLACK, BAUHAUS_BLUE, BAUHAUS_RED, BAUHAUS_YELLOW, CONCRETE, Mode, Rgb, STUDIO_WHITE, WORKSHOP_GOLD,
};
use crate::probe::Images;
use crate::queue::{Item, Kind, waited};

/// Marks the thing in hand: the item the maintainer has open, or the startup step running now.
const IN_HAND: &str = "▌";
/// Columns from a log line's start to its text.
const LOG_TEXT: u16 = 18;

/// How the interface draws: its mode, whether the composition is an image behind the text, and the cell size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) mode: Mode,
    pub(crate) images: Images,
    pub(crate) cell: Cell,
}

/// Each kind of thing that waits on the maintainer takes one primary: decisions Bauhaus Red, approvals Bauhaus
/// Yellow, spec reviews Bauhaus Blue.
const fn kind_colours(kind: Kind) -> (Rgb, Rgb) {
    match kind {
        Kind::Decision => (BAUHAUS_RED, STUDIO_WHITE),
        Kind::Approval => (BAUHAUS_YELLOW, BAUHAUS_BLACK),
        Kind::SpecReview => (BAUHAUS_BLUE, STUDIO_WHITE),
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
    log: Rect,
    keys: Rect,
    queue: Rect,
    fit: Fit,
}

impl Layout {
    fn of(look: &Look, cols: u16, rows: u16) -> Self {
        let geometry = Geometry::new(u32::from(cols) * look.cell.width, u32::from(rows) * look.cell.height);
        let wide = u32::from(cols) > 3 * u32::from(rows);
        let areas = Areas::new(&geometry, look.cell, cols, rows, if wide { 0 } else { 72 });
        let log_rows = rows.saturating_sub(2).saturating_sub(areas.log_row);
        let keys = Rect::new(areas.log_col, rows.saturating_sub(1), areas.log_width, 1);
        if wide {
            let log_width = areas.log_width.saturating_sub(60).min(88);
            let queue_col = areas.log_col + log_width + 6;
            let queue = Rect::new(queue_col, 1, cols.saturating_sub(queue_col + 3), rows.saturating_sub(3));
            let layout = Self {
                log: Rect::new(areas.log_col, areas.log_row, log_width, log_rows),
                keys,
                queue,
                fit: Fit::Composition,
            };
            return if log_width >= 40 && queue.width >= 40 && log_rows >= 6 {
                layout
            } else {
                Self::compact(cols, rows)
            };
        }
        let queue_rows = areas.log_row.saturating_sub(6);
        let queue_width = areas.before_bar(4 + queue_rows.min(22), 3).min(96);
        let layout = Self {
            log: Rect::new(areas.log_col, areas.log_row, areas.log_width, log_rows),
            keys,
            queue: Rect::new(3, 4, queue_width, queue_rows),
            fit: Fit::Composition,
        };
        if areas.log_width >= 40 && queue_width >= 40 && log_rows >= 6 {
            return layout;
        }
        Self::stacked(&areas, cols, rows).unwrap_or_else(|| Self::compact(cols, rows))
    }

    /// Returns the log's rectangle, grown up to the row after the queue's last row in a compact pane, where the queue
    /// is given half the height but seldom fills it.
    fn log_after(&self, queue_end: u16) -> Rect {
        let log = self.log;
        if self.fit != Fit::Compact || queue_end + 1 >= log.y {
            return log;
        }
        let top = queue_end + 1;
        Rect::new(log.x, top, log.width, log.bottom() - top)
    }

    /// The layout for a pane too narrow for a log after the bar: the queue, the log, and the keys stacked above the
    /// bar, each as wide as its lowest row allows, so no text reaches the bar.
    fn stacked(areas: &Areas, cols: u16, rows: u16) -> Option<Self> {
        const LEFT: u16 = 3;
        const TOP: u16 = 4;
        let width_at = |row: u16| areas.before_bar(row, LEFT).min(cols.saturating_sub(LEFT * 2)).min(96);
        let last = (TOP..rows.saturating_sub(1)).take_while(|row| width_at(*row) >= HINTS_WIDTH).last()?;
        let room = last.checked_sub(TOP)?;
        if room < 16 {
            return None;
        }
        let queue_rows = (room / 2).min(24);
        let log_top = TOP + queue_rows + 1;
        let log_rows = last.saturating_sub(log_top + 1);
        Some(Self {
            queue: Rect::new(LEFT, TOP, width_at(TOP + queue_rows), queue_rows),
            log: Rect::new(LEFT, log_top, width_at(log_top + log_rows), log_rows),
            keys: Rect::new(LEFT, last, width_at(last), 1),
            fit: Fit::Composition,
        })
    }

    /// The layout for a terminal too small for the composition's text areas, such as 80 by 24: the queue above the log,
    /// both the full width.
    fn compact(cols: u16, rows: u16) -> Self {
        let width = cols.saturating_sub(4);
        let split = rows / 2;
        Self {
            queue: Rect::new(2, 4, width, split.saturating_sub(4)),
            log: Rect::new(2, split + 1, width, rows.saturating_sub(split + 3)),
            keys: Rect::new(2, rows.saturating_sub(1), width, 1),
            fit: Fit::Compact,
        }
    }
}

/// Draws `model` over the whole of `area`, and returns whether the composition shows behind it. Every cell carries
/// the ground colour, which Herdr extends into the pane's padding.
pub(crate) fn draw(model: &Model, look: &Look, composition: &Composition, area: Rect, buf: &mut Buffer) -> Shown {
    let mut canvas = Canvas { buf, area, look: *look };
    canvas.fill(area, look.mode.ground());
    if model.screen == Screen::Config {
        let config = Rect::new(3, 1, area.width.saturating_sub(6), area.height.saturating_sub(3));
        canvas.config(config, model);
        canvas.keys(Rect::new(3, area.height.saturating_sub(1), config.width, 1), model);
        return Shown::No;
    }
    let layout = Layout::of(look, area.width, area.height);
    if layout.fit == Fit::Composition && look.images == Images::TextOnly {
        canvas.composition_in_cells(composition);
    }
    canvas.head(model);
    if model.phase == Phase::Running {
        let queue_end = canvas.queue(layout.queue, model);
        canvas.log(layout.log_after(queue_end), model);
    } else {
        canvas.steps(layout.log, model);
    }
    canvas.keys(layout.keys, model);
    if layout.fit == Fit::Composition { Shown::Yes } else { Shown::No }
}

/// One row of the log as drawn: an entry's first row, a wrapped row after it, or a blank row between entries.
enum LogRow<'a> {
    First(&'a LogLine),
    Rest(&'a LogLine, String),
    Gap,
}

/// The verb of the line that opens a pass, which the log sets apart from the pass before.
const PASS_OPENS: &str = "pass";

/// Returns the log's rows up to the newest entry not scrolled past, each entry's text wrapped to `text_width`.
fn log_rows(model: &Model, text_width: usize) -> Vec<LogRow<'_>> {
    let shown = model.log.len().saturating_sub(model.log_back);
    let mut rows = Vec::new();
    let mut wrapped_before = false;
    for line in model.log.iter().take(shown) {
        let wrapped = wrap(&line.text, text_width);
        let wraps = wrapped.len() > 1;
        if !rows.is_empty() && (wraps || wrapped_before || line.verb == PASS_OPENS) {
            rows.push(LogRow::Gap);
        }
        rows.push(LogRow::First(line));
        rows.extend(wrapped.into_iter().skip(1).map(|rest| LogRow::Rest(line, rest)));
        wrapped_before = wraps;
    }
    rows
}

struct Canvas<'a> {
    buf: &'a mut Buffer,
    area: Rect,
    look: Look,
}

impl Canvas<'_> {
    fn ink(&self) -> Style {
        Style::new().fg(self.look.mode.ink().color())
    }

    fn bold(&self) -> Style {
        self.ink().add_modifier(Modifier::BOLD)
    }

    fn quiet() -> Style {
        Style::new().fg(CONCRETE.color())
    }

    fn put(&mut self, x: u16, y: u16, text: &str, style: Style, width: u16) -> u16 {
        if y >= self.area.bottom() || x >= self.area.right() || width == 0 {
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

    /// Paints the bars and bands into cell backgrounds, for a terminal that shows no images.
    fn composition_in_cells(&mut self, composition: &Composition) {
        self.fill(self.area, self.look.mode.ground());
        let cell = self.look.cell;
        let geometry =
            Geometry::new(u32::from(self.area.width) * cell.width, u32::from(self.area.height) * cell.height);
        for y in 0..self.area.height {
            for x in 0..self.area.width {
                let centre = |at: u16, size: u32| (i64::from(at) * i64::from(size) + i64::from(size) / 2) * 1000;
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
            (Phase::Running, egregore_domain::ports::DaemonPollingState::Paused) => "paused".to_owned(),
            (Phase::Running, egregore_domain::ports::DaemonPollingState::Polling) => model
                .next_pass
                .as_deref()
                .map_or_else(|| "polling".to_owned(), |at| format!("polling · next pass {}", clock(at))),
        };
        let bold = self.bold();
        self.put(3, 1, "egregore", bold, 40);
        self.put(3, 2, &status, Self::quiet(), 60);
    }

    fn steps(&mut self, rect: Rect, model: &Model) {
        let first = model.steps.len().saturating_sub(usize::from(rect.height));
        for (row, step) in (rect.y..).zip(model.steps.iter().skip(first)) {
            self.put(rect.x, row, &step.label, Self::quiet(), 9);
            let (text, style) = match step.state {
                StepState::Running => {
                    self.put(rect.x.saturating_sub(1), row, IN_HAND, Style::new().fg(WORKSHOP_GOLD.color()), 1);
                    (format!("{} …", step.text), self.ink())
                }
                StepState::Done => (step.text.clone(), self.ink()),
                StepState::Warning => {
                    self.put(rect.x.saturating_sub(1), row, "!", Style::new().fg(BAUHAUS_RED.color()), 1);
                    (step.text.clone(), Style::new().fg(BAUHAUS_RED.color()))
                }
            };
            self.put(rect.x + 10, row, &text, style, rect.width.saturating_sub(10));
        }
    }

    /// Draws the newest log lines that fit in `rect`, each wrapped at word breaks, its later rows indented.
    /// Draws the log's newest entries up to `log_back` from the bottom of `rect`, with a blank row before each pass and
    /// around each entry that wraps, and says how many newer entries a scrolled-back view leaves out.
    fn log(&mut self, rect: Rect, model: &Model) {
        let mut rect = rect;
        if model.log_back > 0 && rect.height > 0 {
            rect.height -= 1;
            let newer = format!("↓ {} newer", model.log_back);
            self.put(
                rect.x + LOG_TEXT + 2,
                rect.bottom(),
                &newer,
                Self::quiet(),
                rect.width.saturating_sub(LOG_TEXT + 2),
            );
        }
        let rows = log_rows(model, usize::from(rect.width.saturating_sub(LOG_TEXT + 2)).max(8));
        let first = rows.len().saturating_sub(usize::from(rect.height));
        for (row, entry) in (rect.y..).zip(rows.into_iter().skip(first)) {
            match entry {
                LogRow::Gap => {}
                LogRow::First(line) => self.log_line(rect, row, line),
                LogRow::Rest(line, rest) => {
                    let style = self.text_style(line.tone);
                    self.put(rect.x + LOG_TEXT + 2, row, &rest, style, rect.width.saturating_sub(LOG_TEXT + 2));
                }
            }
        }
    }

    /// Draws the machine config from its line at `config_top`: tables in bold, comments quiet, and keys in ink.
    fn config(&mut self, rect: Rect, model: &Model) {
        for (row, line) in (rect.y..rect.bottom()).zip(model.config.iter().skip(model.config_top)) {
            let style = match line.trim_start().chars().next() {
                Some('[') => self.bold(),
                Some('#') => Self::quiet(),
                _ => self.ink(),
            };
            self.put(rect.x, row, line, style, rect.width);
        }
    }

    fn text_style(&self, tone: Tone) -> Style {
        match tone {
            Tone::Plain | Tone::Waiting(_) => self.ink(),
            Tone::Quiet => Self::quiet(),
            Tone::Warning => Style::new().fg(BAUHAUS_RED.color()),
        }
    }

    fn log_line(&mut self, rect: Rect, row: u16, line: &LogLine) {
        let text_width = usize::from(rect.width.saturating_sub(LOG_TEXT + 2)).max(8);
        let first = wrap(&line.text, text_width).into_iter().next().unwrap_or_default();
        self.put(rect.x, row, &line.time, Self::quiet(), 5);
        let (verb_style, text_style) = match line.tone {
            Tone::Plain => (self.bold(), self.ink()),
            Tone::Quiet => (Self::quiet(), Self::quiet()),
            Tone::Warning => (
                Style::new().fg(BAUHAUS_RED.color()).add_modifier(Modifier::BOLD),
                Style::new().fg(BAUHAUS_RED.color()),
            ),
            Tone::Waiting(kind) => {
                self.chip(rect.x + 6, row, kind, &format!("{} {}", kind.glyph(), kind.singular()));
                let ink = self.ink();
                self.put(rect.x + LOG_TEXT, row, &first, ink, rect.width.saturating_sub(LOG_TEXT));
                return;
            }
        };
        self.put(rect.x + 6, row, &line.verb, verb_style, 9);
        self.put(rect.x + LOG_TEXT, row, &first, text_style, rect.width.saturating_sub(LOG_TEXT));
    }

    /// Draws a kind's chip, `label` with a cell of padding each side, and returns the column after it.
    fn chip(&mut self, x: u16, y: u16, kind: Kind, label: &str) -> u16 {
        let (ground, ink) = kind_colours(kind);
        let style = Style::new().bg(ground.color()).fg(ink.color()).add_modifier(Modifier::BOLD);
        self.put(x, y, &format!(" {label} "), style, 40)
    }

    /// Draws the queue and the counts under it, and returns the row after them.
    fn queue(&mut self, rect: Rect, model: &Model) -> u16 {
        let mut y = rect.y;
        if let Some(item) = model.open_item() {
            y = self.open_panel(rect, item, model);
        }
        let rest = Rect::new(rect.x, y, rect.width, rect.bottom().saturating_sub(y));
        y = if rect.width >= 100 || rect.height < 16 { self.columns(rest, model) } else { self.groups(rest, model) };
        self.counts(Rect::new(rect.x, y + 1, rect.width, rect.bottom().saturating_sub(y + 1)), model)
    }

    /// Lists each kind under its chip, one above the other, and returns the row after them.
    fn groups(&mut self, rect: Rect, model: &Model) -> u16 {
        let cap = usize::from(rect.height.saturating_sub(12) / 3).max(1);
        let mut y = rect.y;
        for kind in Kind::ALL {
            let end = self.chip(rect.x, y, kind, &format!("{} {}", kind.glyph(), kind.heading()));
            let bold = self.bold();
            self.put(end + 1, y, &model.queue.count(kind).to_string(), bold, 6);
            y += 1;
            y = self.items(Rect::new(rect.x + 2, y, rect.width.saturating_sub(2), 0), kind, cap, model) + 1;
        }
        y
    }

    /// Lists the kinds side by side, one column each, and returns the row after the longest.
    fn columns(&mut self, rect: Rect, model: &Model) -> u16 {
        let width = rect.width.saturating_sub(4) / 3;
        let cap = usize::from(rect.height.saturating_sub(8)).max(1);
        let mut bottom = rect.y;
        for (kind, x) in Kind::ALL.into_iter().zip((0..).map(|i| rect.x + i * (width + 2))) {
            let end = self.chip(x, rect.y, kind, &format!("{} {}", kind.glyph(), kind.heading()));
            let bold = self.bold();
            self.put(end + 1, rect.y, &model.queue.count(kind).to_string(), bold, 6);
            bottom = bottom.max(self.items(Rect::new(x, rect.y + 2, width, 0), kind, cap, model));
        }
        bottom + 1
    }

    /// Lists up to `cap` items of `kind` from the top of `rect` and returns the row after them.
    fn items(&mut self, rect: Rect, kind: Kind, cap: usize, model: &Model) -> u16 {
        let mut y = rect.y;
        let items: Vec<&Item> = model.queue.of_kind(kind).collect();
        for (index, item) in items.iter().take(cap).enumerate() {
            if model.open == Some(kind) && index == 0 {
                self.put(rect.x.saturating_sub(1), y, IN_HAND, Style::new().fg(WORKSHOP_GOLD.color()), 1);
            }
            let age = waited(item.since, model.now);
            let bold = self.bold();
            let after = self.put(rect.x, y, &item.issue, bold, rect.width);
            let room = rect.right().saturating_sub(after + 2 + width_of(&age));
            let ink = self.ink();
            self.put(after + 1, y, &item.title, ink, room);
            self.put(rect.right().saturating_sub(width_of(&age)), y, &age, Self::quiet(), width_of(&age));
            y += 1;
        }
        if items.len() > cap {
            let bold = self.bold();
            self.put(rect.x, y, &format!("+{} more", items.len() - cap), bold, rect.width);
            y += 1;
        }
        if items.is_empty() {
            self.put(rect.x, y, "none", Self::quiet(), rect.width);
            y += 1;
        }
        y
    }

    fn counts(&mut self, rect: Rect, model: &Model) -> u16 {
        let (x, y, width) = (rect.x, rect.y, rect.width);
        if rect.height == 0 {
            return y;
        }
        let mut at = x;
        let queued = model.queued.map_or_else(|| "–".to_owned(), |count| count.to_string());
        for (count, label) in [
            (model.agents.working.to_string(), "working"),
            (model.agents.waiting.to_string(), "waiting"),
            (model.agents.stalled.len().to_string(), "stalled"),
            (queued, "queued"),
        ] {
            let bold = self.bold();
            at = self.put(at, y, &count, bold, width);
            at = self.put(at + 1, y, label, Self::quiet(), width) + 2;
        }
        let mut row = y + 1;
        if !model.agents.stalled.is_empty() && row < rect.bottom() {
            let ink = self.ink();
            self.put(x, row, &format!("stalled {}", model.agents.stalled.join(", ")), ink, width);
            row += 1;
        }
        if row < rect.bottom() {
            let watching = if model.demiurge.is_empty() {
                "no demiurge found".to_owned()
            } else {
                format!("the demiurge is watching · {}", model.demiurge)
            };
            self.put(x, row, &watching, Self::quiet(), width);
            row += 1;
        }
        row
    }

    /// Draws the open item above the queue and returns the row after it.
    fn open_panel(&mut self, rect: Rect, item: &Item, model: &Model) -> u16 {
        let (ground, ink) = kind_colours(item.kind);
        let header = Style::new().bg(ground.color()).fg(ink.color()).add_modifier(Modifier::BOLD);
        self.fill(Rect::new(rect.x, rect.y, rect.width, 1), ground);
        let title = format!("{} {} {} {}", item.kind.glyph(), item.kind.noun(), item.issue, item.title);
        let right = [waited(item.since, model.now), item.asker.clone()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let right_width = width_of(&right);
        self.put(rect.x + 1, rect.y, &title, header, rect.width.saturating_sub(right_width + 3));
        self.put(
            rect.right().saturating_sub(right_width + 1),
            rect.y,
            &right,
            header.remove_modifier(Modifier::BOLD),
            right_width,
        );
        let body = Rect::new(rect.x + 2, rect.y + 2, rect.width.saturating_sub(4), 0);
        let mut y = match item.kind {
            Kind::Decision => self.decision_body(body, item),
            Kind::Approval => self.approval_body(body, item),
            Kind::SpecReview => self.spec_body(body, item),
        };
        let more = model.queue.count(item.kind).saturating_sub(1);
        if more > 0 {
            y += 1;
            self.put(body.x, y, &format!("{more} more after this one"), Self::quiet(), body.width);
            y += 1;
        }
        y + 1
    }

    fn decision_body(&mut self, body: Rect, item: &Item) -> u16 {
        let bold = self.bold();
        let mut y = self.wrapped(body.x, body.y, &item.question, bold, body.width, 3);
        if !item.why.is_empty() {
            y = self.wrapped(body.x, y + 1, &format!("Why now: {}", item.why), self.ink(), body.width, 3);
        }
        if !item.background.is_empty() {
            y = self.wrapped(body.x, y + 1, &item.background, Self::quiet(), body.width, 3);
        }
        y += 1;
        for (number, option) in (1..).zip(item.options.iter().take(9)) {
            let end = self.chip(body.x, y, Kind::Decision, &number.to_string());
            let ink = self.ink();
            let end = self.put(end + 1, y, option, ink, body.width.saturating_sub(4));
            if item.recommendation.as_ref() == Some(option) {
                self.put(end + 1, y, "· recommended", Self::quiet(), body.right().saturating_sub(end + 1));
            }
            y += 1;
        }
        y
    }

    fn approval_body(&mut self, body: Rect, item: &Item) -> u16 {
        let mut y = body.y;
        for (path, reason) in &item.files {
            let bold = self.bold();
            self.put(body.x, y, &format!("{} wants to edit {path}", item.asker), bold, body.width);
            y = self.wrapped(body.x, y + 1, &format!("Why: {reason}"), self.ink(), body.width, 3) + 1;
        }
        if item.files.is_empty() {
            let bold = self.bold();
            y = self.wrapped(body.x, y, &item.question, bold, body.width, 3);
        }
        y
    }

    fn spec_body(&mut self, body: Rect, item: &Item) -> u16 {
        let bold = self.bold();
        let file = item.spec_file.as_deref().unwrap_or("the issue's description");
        self.put(body.x, body.y, &format!("spec in {file}"), bold, body.width);
        self.wrapped(
            body.x,
            body.y + 1,
            "The spec agent waits for your review. y approves the spec as written. e opens it in your editor, and saving \
             it approves your revision.",
            Self::quiet(),
            body.width,
            3,
        )
    }

    /// Writes `text` broken at spaces into at most `lines` lines of `width`, and returns the row after it.
    fn wrapped(&mut self, x: u16, y: u16, text: &str, style: Style, width: u16, lines: u16) -> u16 {
        let mut row = y;
        for line in wrap(text, usize::from(width)).into_iter().take(usize::from(lines)) {
            self.put(x, row, &line, style, width);
            row += 1;
        }
        row
    }

    fn keys(&mut self, rect: Rect, model: &Model) {
        let red = Style::new().fg(BAUHAUS_RED.color());
        match &model.prompt {
            Prompt::Writing(text) => {
                let bold = self.bold();
                let end = self.put(rect.x, rect.y, "answer ›", Self::quiet(), rect.width);
                self.put(end + 1, rect.y, &format!("{text}▏"), bold, rect.width.saturating_sub(10));
                return;
            }
            Prompt::ConfirmStop => {
                self.put(rect.x, rect.y, "quit egregore? press q to quit", red, rect.width);
                return;
            }
            Prompt::None => {}
        }
        if let Some(notice) = &model.notice {
            self.put(rect.x, rect.y, notice, red, rect.width);
            return;
        }
        let mut x = rect.x;
        for (key, what) in hints(model) {
            let bold = self.bold();
            x = self.put(x, rect.y, key, bold, rect.right().saturating_sub(x));
            x = self.put(x + 1, rect.y, what, Self::quiet(), rect.right().saturating_sub(x + 1)) + 2;
        }
    }
}

/// Keeps `HH:MM` from an RFC 3339 time.
fn clock(time: &str) -> &str {
    time.get(11..16).unwrap_or(time)
}

fn width_of(text: &str) -> u16 {
    u16::try_from(text.chars().count()).unwrap_or(u16::MAX)
}

/// Splits `text` into rows of at most `width` columns at spaces, splitting a word only when it is longer than a row.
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

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use super::{Fit, HINTS_WIDTH, Layout, Look, draw};
    use crate::composition::{Composition, Shown};
    use crate::geometry::Cell;
    use crate::log::LogLine;
    use crate::model::{Agents, Model, Phase, Snapshot, Update};
    use crate::palette::{BAUHAUS_BLACK, BAUHAUS_YELLOW, Mode};
    use crate::probe::Images;
    use crate::queue::{Answerable, Item, Kind, Queue};
    use egregore_domain::ports::DaemonPollingState;

    fn item(kind: Kind, answer: Answerable) -> Item {
        Item {
            kind,
            answer,
            repo: "a/b".to_owned(),
            issue: "#461".to_owned(),
            title: "status as json".to_owned(),
            since: Some(0),
            asker: "t14".to_owned(),
            question: "Edit Cargo.toml?".to_owned(),
            why: String::new(),
            background: String::new(),
            options: vec!["Yes".to_owned(), "No".to_owned()],
            recommendation: None,
            files: vec![("crates/domain/Cargo.toml".to_owned(), "add the views port".to_owned())],
            spec_file: None,
        }
    }

    fn running_model(agents: usize) -> Model {
        let mut model = Model::new();
        model.start_running("2026-12-13T16:40:00-06:00");
        let items = vec![
            item(Kind::Decision, Answerable::Decision(3)),
            item(Kind::Approval, Answerable::Decision(7)),
            item(Kind::SpecReview, Answerable::Spec { repo: "a/b".to_owned(), issue: "#512".to_owned() }),
        ];
        model.update(Update::Snapshot(Snapshot {
            queue: Queue::of(items),
            agents: Agents { working: agents, waiting: 0, stalled: vec!["t1q4".to_owned()] },
            polling: DaemonPollingState::Polling,
            now: 3_000,
            time: "2026-12-13T16:42:00-06:00".to_owned(),
        }));
        for minute in 0..40 {
            model.update(Update::Log(LogLine::step(
                "merged",
                &format!("egregore #{minute}"),
                "16:43",
                crate::log::Tone::Plain,
            )));
        }
        model
    }

    fn render(model: &Model, images: Images, cols: u16, rows: u16) -> Buffer {
        let area = Rect::new(0, 0, cols, rows);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Day, images, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Day, rule: Shown::Yes, band: Shown::Yes };
        draw(model, &look, &composition, area, &mut buf);
        buf
    }

    fn text(buf: &Buffer) -> String {
        let area = buf.area;
        (0..area.height)
            .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol().to_owned()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn every_kind_shows_its_shape_in_its_chip_in_both_splits_and_a_small_terminal() {
        // Setup
        let model = running_model(57);

        for (cols, rows) in [(143, 76), (286, 38), (80, 24)] {
            // Execute
            let shown = text(&render(&model, Images::Kitty, cols, rows));

            // Assert
            for chip in ["■ decisions", "▲ approvals", "● specs"] {
                assert!(shown.contains(chip), "{cols}x{rows} lacks {chip}:\n{shown}");
            }
            assert!(shown.contains("57 working"), "{cols}x{rows}:\n{shown}");
        }
    }

    #[test]
    fn an_approval_chip_is_bauhaus_yellow_on_ground_that_reaches_the_corner() {
        // Setup
        let model = running_model(3);

        // Execute
        let buf = render(&model, Images::Kitty, 143, 76);

        // Assert
        let shown = text(&buf);
        let row = shown.lines().position(|line| line.contains("▲ approvals")).expect("an approval chip");
        let line: Vec<char> = shown.lines().nth(row).expect("row").chars().collect();
        let col = line.iter().position(|c| *c == '▲').expect("glyph");
        let (row, col) = (u16::try_from(row).expect("row"), u16::try_from(col).expect("col"));
        assert_eq!(buf[(col, row)].bg, BAUHAUS_YELLOW.color());
        assert_eq!(buf[(0, 0)].bg, Mode::Day.ground().color());
    }

    #[test]
    fn a_terminal_without_images_gets_the_bands_in_cell_backgrounds() {
        // Setup
        let model = running_model(3);

        // Execute
        let buf = render(&model, Images::TextOnly, 143, 76);

        // Assert
        let yellow_cells = buf.content().iter().filter(|cell| cell.bg == BAUHAUS_YELLOW.color()).count();
        assert!(yellow_cells > 20, "{yellow_cells}");
    }

    #[test]
    fn while_starting_the_head_says_initializing_and_only_quit_is_offered() {
        // Setup
        let mut model = Model::new();
        model.begin_step("config", "reading the config");

        // Execute
        let shown = text(&render(&model, Images::Kitty, 143, 76));

        // Assert
        assert_eq!(model.phase, Phase::Initializing);
        assert!(shown.contains("[egregore: initializing]"), "{shown}");
        assert!(shown.contains("reading the config …"), "{shown}");
        assert!(shown.contains("q quit"), "{shown}");
    }
    fn approvals_only(lines: &[&str]) -> Model {
        let mut model = Model::new();
        model.start_running("2026-12-13T16:40:00-06:00");
        model.update(Update::Snapshot(Snapshot {
            queue: Queue::of(vec![item(Kind::Approval, Answerable::Decision(7))]),
            agents: Agents { working: 2, waiting: 0, stalled: Vec::new() },
            polling: DaemonPollingState::Paused,
            now: 3_000,
            time: "2026-12-13T16:42:00-06:00".to_owned(),
        }));
        for line in lines {
            model.update(Update::Log(LogLine::step("merged", line, "16:43", crate::log::Tone::Plain)));
        }
        model
    }

    fn render_night(model: &Model, cols: u16, rows: u16) -> Buffer {
        let area = Rect::new(0, 0, cols, rows);
        let mut buf = Buffer::empty(area);
        let look = Look { mode: Mode::Night, images: Images::TextOnly, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Night, rule: Shown::No, band: Shown::No };
        draw(model, &look, &composition, area, &mut buf);
        buf
    }

    #[test]
    fn no_text_lands_on_the_bar_or_a_band_in_a_half_width_pane() {
        // Setup
        let long = "Pass complete in 5s: 0 launched, 0 repaired, 0 cleaned, 0 paused (default branch red), 3 active.";
        let model = approvals_only(&[long; 30]);

        for (cols, rows) in [(136, 73), (85, 78), (56, 73), (HINTS_WIDTH + 6, 73)] {
            // Execute
            let buf = render_night(&model, cols, rows);

            // Assert
            let bare = render_night(&Model::new(), cols, rows);
            for y in 0..rows {
                for x in 0..cols {
                    let (cell, under) = (&buf[(x, y)], bare[(x, y)].bg);
                    assert!(
                        cell.symbol() == " " || under == BAUHAUS_BLACK.color(),
                        "{cols}x{rows}: {:?} at ({x}, {y}) sits on {under:?}",
                        cell.symbol(),
                    );
                }
            }
        }
    }

    #[test]
    fn a_long_log_line_wraps_to_its_last_word_instead_of_running_off() {
        // Setup
        let model =
            approvals_only(&["the reconciler skipped acme/widgets because the forge answered 502 twice lastword"]);

        // Execute
        let shown = text(&render_night(&model, 85, 78));

        // Assert
        assert!(shown.contains("lastword"), "{shown}");
    }

    #[test]
    fn a_chip_in_the_log_keeps_a_space_between_itself_and_the_time() {
        // Setup
        let mut model = approvals_only(&[]);
        model.update(Update::Log(LogLine {
            time: "16:44".to_owned(),
            verb: "approval".to_owned(),
            text: "#461 status as json".to_owned(),
            tone: crate::log::Tone::Waiting(Kind::Approval),
        }));

        // Execute
        let buf = render_night(&model, 136, 73);

        // Assert
        let area = buf.area;
        let time_end = (0..area.height)
            .flat_map(|y| (0..area.width.saturating_sub(5)).map(move |x| (x, y)))
            .find(|&(x, y)| (0..5).map(|i| buf[(x + i, y)].symbol()).collect::<String>() == "16:44")
            .map(|(x, y)| (x + 5, y));
        let (x, y) = time_end.expect("the waiting line's time");
        assert_eq!(buf[(x, y)].symbol(), " ");
        assert_eq!(buf[(x, y)].bg, BAUHAUS_BLACK.color());
        assert_eq!(buf[(x + 1, y)].bg, BAUHAUS_YELLOW.color());
        let chip: String = (x + 1..x + 13).map(|at| buf[(at, y)].symbol()).collect();
        assert_eq!(chip.trim(), "▲ approval");
    }

    #[test]
    fn an_open_decision_says_why_now_and_marks_the_recommended_option() {
        // Setup
        let mut decision = item(Kind::Decision, Answerable::Decision(3));
        decision.why = "the classifier held the diff".to_owned();
        decision.recommendation = Some("No".to_owned());
        let mut model = Model::new();
        model.start_running("2026-12-13T16:40:00-06:00");
        model.update(Update::Snapshot(Snapshot {
            queue: Queue::of(vec![decision]),
            agents: Agents { working: 0, waiting: 0, stalled: Vec::new() },
            polling: DaemonPollingState::Paused,
            now: 3_000,
            time: "2026-12-13T16:42:00-06:00".to_owned(),
        }));
        model.apply(crate::model::Action::Open(Kind::Decision));

        // Execute
        let shown = text(&render_night(&model, 136, 73));

        // Assert
        assert!(shown.contains("Why now: the classifier held the diff"), "{shown}");
        assert!(shown.contains("No · recommended"), "{shown}");
        assert!(!shown.contains("Yes · recommended"), "{shown}");
    }

    #[test]
    fn wrapping_breaks_at_spaces_and_splits_only_a_word_longer_than_a_row() {
        // Setup
        let text = "one two abcdefghijkl three";

        // Execute
        let rows = super::wrap(text, 8);

        // Assert
        assert_eq!(rows, ["one two", "abcdefgh", "ijkl", "three"]);
    }
    #[test]
    fn a_pane_just_wide_enough_for_the_key_hints_and_margins_keeps_the_composition() {
        // Setup
        let look = Look { mode: Mode::Night, images: Images::Kitty, cell: Cell::ASSUMED };
        let fits = HINTS_WIDTH + 6;

        // Execute
        let (wide_enough, too_narrow) = (Layout::of(&look, fits, 73).fit, Layout::of(&look, fits - 1, 73).fit);

        // Assert
        assert_eq!((wide_enough, too_narrow), (Fit::Composition, Fit::Compact));
    }
    #[test]
    fn the_composition_shows_behind_the_queue_but_not_behind_the_config_or_a_compact_pane() {
        // Setup
        let look = Look { mode: Mode::Night, images: Images::Kitty, cell: Cell::ASSUMED };
        let composition = Composition { mode: Mode::Night, rule: Shown::No, band: Shown::No };
        let queue = running_model(1);
        let mut config = running_model(1);
        config.screen = crate::model::Screen::Config;
        let shows = |model: &Model, cols: u16, rows: u16| {
            let area = Rect::new(0, 0, cols, rows);
            draw(model, &look, &composition, area, &mut Buffer::empty(area))
        };

        // Execute
        let shown = (shows(&queue, 143, 76), shows(&config, 143, 76), shows(&queue, 80, 24));

        // Assert
        assert_eq!(shown, (Shown::Yes, Shown::No, Shown::No));
    }

    #[test]
    fn the_config_view_starts_at_its_top_line_and_drops_the_lines_above() {
        // Setup
        let mut model = running_model(0);
        model.screen = crate::model::Screen::Config;
        model.config = ["[demiurge]", "show = \"daemon\"", "# night by default", "interface_mode = \"night\""]
            .map(str::to_owned)
            .to_vec();
        model.config_top = 1;

        // Execute
        let shown = text(&render_night(&model, 80, 24));

        // Assert
        assert!(!shown.contains("[demiurge]"), "{shown}");
        assert!(shown.contains("show = \"daemon\"") && shown.contains("interface_mode = \"night\""), "{shown}");
        assert!(shown.contains("↑ ↓ scroll"), "{shown}");
    }

    fn row_of(shown: &str, needle: &str) -> Option<usize> {
        shown.lines().position(|line| line.contains(needle))
    }

    #[test]
    fn in_a_compact_pane_the_log_starts_right_under_the_counts() {
        // Setup
        let lines: Vec<String> = (0..40).map(|n| format!("entry-{n}.")).collect();
        let model = approvals_only(&lines.iter().map(String::as_str).collect::<Vec<_>>());

        // Execute
        let shown = text(&render_night(&model, 80, 24));

        // Assert
        let watching = row_of(&shown, "no demiurge found").expect("the demiurge line");
        let first_entry = shown.lines().position(|line| line.contains("entry-")).expect("a log entry");
        assert_eq!(first_entry, watching + 2, "{shown}");
    }

    #[test]
    fn a_wrapped_entry_gets_a_blank_row_on_each_side() {
        // Setup
        let long = "the reconciler skipped acme/widgets because the forge answered 502 twice and then omega";
        let model = approvals_only(&["alpha", long, "beta"]);

        // Execute
        let shown = text(&render_night(&model, 80, 24));

        // Assert
        let rows = ["alpha", "the reconciler", "omega", "beta"].map(|needle| row_of(&shown, needle));
        let [Some(alpha), Some(first), Some(last), Some(beta)] = rows else {
            panic!("missing a row: {rows:?}\n{shown}");
        };
        assert_eq!((first, beta), (alpha + 2, last + 2), "{shown}");
    }

    #[test]
    fn a_scrolled_back_log_hides_the_newest_entries_and_counts_them() {
        // Setup
        let lines: Vec<String> = (0..40).map(|n| format!("entry-{n}.")).collect();
        let mut model = approvals_only(&lines.iter().map(String::as_str).collect::<Vec<_>>());
        for _ in 0..3 {
            model.apply(crate::model::Action::Scroll(crate::model::Scroll::Up));
        }

        // Execute
        let shown = text(&render_night(&model, 80, 24));

        // Assert
        assert!(shown.contains("entry-36.") && !shown.contains("entry-37."), "{shown}");
        assert!(shown.contains("↓ 3 newer"), "{shown}");
    }

    #[test]
    fn the_counts_line_ends_with_the_queued_count_once_a_pass_reports_it() {
        // Setup
        let mut model = running_model(1);
        let before = text(&render(&model, Images::Kitty, 143, 76));

        // Execute
        model.update(Update::Queued(4));
        let after = text(&render(&model, Images::Kitty, 143, 76));

        // Assert
        assert!(before.contains("stalled  – queued"), "{before}");
        assert!(after.contains("stalled  4 queued"), "{after}");
    }
}
