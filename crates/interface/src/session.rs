//! Owns the terminal while the interface runs: enters it, draws each change, reads keys and mouse clicks, flushes
//! batched engagement events, and hands the terminal back.

use std::env;
use std::io::{self, Write as _};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use egregore_contracts::DaemonPollingState;
use egregore_contracts::window::window_socket;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind, MouseButton, MouseEventKind,
};
use ratatui::crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::crossterm::{cursor, execute};
use ratatui::layout::Position;

use crate::board::{BoardLinkWidget, BoardStatus, Panel, SlotWidget};
use crate::composition::{Composition, Shown};
use crate::geometry::Cell;
use crate::keys::{action, wheel};
use crate::model::{Action, Command, Model, Notice, Phase, StepState, Update};
use crate::view::{self, Drawn, Look};
use egregore_style::kitty;
use egregore_style::palette::{ModeChoice, Rgb};
use egregore_style::probe::{self, Host, Images};

/// How often the interface looks for keys, mouse events, and updates.
const TICK: Duration = Duration::from_millis(200);
/// The longest side of the composition image in pixels.
const IMAGE_SIDE: u32 = 1280;

/// What the interface needs to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub mode: ModeChoice,
}

/// Carries out what the operator asks for in the interface.
pub trait Operator {
    /// Performs `command`.
    ///
    /// # Errors
    ///
    /// Returns a message for the operator when the command fails.
    fn perform(&self, command: &Command) -> Result<(), String>;

    /// Returns the machine config's text for the config view.
    ///
    /// # Errors
    ///
    /// Returns a message for the operator when the config cannot be read.
    fn config(&self) -> Result<String, String>;
}

/// The interface, holding the terminal from `enter` until it is dropped.
#[derive(Debug)]
pub struct Interface {
    terminal: DefaultTerminal,
    model: Model,
    look: Look,
    /// The terminal's background as it answered at startup, which `ModeChoice::Auto` follows.
    background: Option<Rgb>,
    slot_widget: Box<dyn SlotWidget>,
    frame: Frame,
    /// The composition and pane size of the image the terminal shows, so it is sent again only when one changes.
    shown: Option<(Composition, u16, u16)>,
}

impl Interface {
    /// Takes over the terminal and shows the composition with `[egregore: initializing]`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the terminal cannot be set up.
    pub fn enter(settings: &Settings) -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let program = env::var("TERM_PROGRAM").ok();
        let host = match window_socket() {
            Some(_) => Host::Window,
            None => Host::Program(program.as_deref()),
        };
        let probe = probe::ask(host)?;
        let mode = settings.mode.resolve(probe.background);
        take()?;
        let terminal = ratatui::Terminal::new(ratatui::backend::CrosstermBackend::new(io::stdout()))?;
        let look = Look { mode, images: probe.images, cell: Cell::ASSUMED };
        let mut interface = Self {
            terminal,
            model: Model::new(),
            look,
            background: probe.background,
            slot_widget: Box::new(BoardLinkWidget),
            frame: Frame::Stale,
            shown: None,
        };
        interface.draw()?;
        Ok(interface)
    }

    /// Replaces the default slot widget with a custom user/mod widget.
    pub fn set_slot_widget(&mut self, widget: Box<dyn SlotWidget>) {
        self.slot_widget = widget;
    }

    /// Shows startup step `label` as running, saying what it is `doing`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the terminal cannot be drawn.
    pub fn begin_step(&mut self, label: &str, doing: &str) -> io::Result<()> {
        self.model.begin_step(label, doing);
        self.draw()
    }

    /// Shows startup step `label` as finished with what it found.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the terminal cannot be drawn.
    pub fn finish_step(&mut self, label: &str, text: &str) -> io::Result<()> {
        self.model.finish_step(label, text, StepState::Done);
        self.draw()
    }

    /// Records the aeon's terminal for the status line until the first swarm snapshot replaces it.
    pub fn name_aeon(&mut self, terminal: &str) {
        terminal.clone_into(&mut self.model.agents.aeon);
    }

    /// Shows a startup warning on its own line.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the terminal cannot be drawn.
    pub fn warn(&mut self, label: &str, text: &str) -> io::Result<()> {
        self.model.finish_step(label, text, StepState::Warning);
        self.draw()
    }

    /// Hands the terminal back while `work` runs, after printing `notice`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the terminal cannot be handed back or taken again.
    pub fn suspended<T>(&mut self, notice: &str, work: impl FnOnce() -> T) -> io::Result<T> {
        self.release()?;
        writeln!(io::stdout(), "{notice}\r")?;
        let outcome = work();
        terminal::enable_raw_mode()?;
        take()?;
        self.terminal.clear()?;
        self.shown = None;
        self.draw()?;
        Ok(outcome)
    }

    /// Runs the interface until the operator stops it or `keep_running` turns false.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the terminal cannot be drawn or read.
    pub fn run(
        &mut self,
        time: &str,
        updates: &Receiver<Update>,
        operator: &dyn Operator,
        keep_running: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        self.model.start_running(time);
        self.frame = Frame::Stale;
        while keep_running() {
            for asked in self.take_updates(updates) {
                self.perform(&asked, operator)?;
            }
            self.flush_engagement(operator, FlushMode::Due);
            if self.model.expire_notice(Instant::now()) {
                self.frame = Frame::Stale;
            }
            if self.frame == Frame::Stale {
                self.draw()?;
            }
            if !event::poll(TICK)? {
                continue;
            }
            let command = self.handle(&event::read()?);
            self.flush_engagement(operator, FlushMode::Due);
            let Some(command) = command else {
                continue;
            };
            if command == Command::Quit {
                self.flush_engagement(operator, FlushMode::Force);
                return Ok(());
            }
            self.perform(&command, operator)?;
        }
        self.flush_engagement(operator, FlushMode::Force);
        Ok(())
    }

    /// Applies every waiting update and returns the commands they ask for.
    fn take_updates(&mut self, updates: &Receiver<Update>) -> Vec<Command> {
        let mut asked = Vec::new();
        while let Ok(update) = updates.try_recv() {
            if let Update::Mode(choice) = &update {
                self.look = self.look.in_mode(*choice, self.background);
            }
            asked.extend(self.model.update(update));
            self.frame = Frame::Stale;
        }
        asked
    }

    /// Applies one terminal event to the model and returns the command it asks for, if any.
    fn handle(&mut self, event: &Event) -> Option<Command> {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                self.frame = Frame::Stale;
                action(&self.model, *key).and_then(|act| self.model.apply(act))
            }
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                let at = Position::new(mouse.column, mouse.row);
                let hit = self.model.board_link_rect.is_some_and(|rect| rect.contains(at));
                if !hit || self.model.phase != Phase::Running {
                    return None;
                }
                self.frame = Frame::Stale;
                self.model.apply(Action::SwitchPanel(Panel::Board))
            }
            Event::Mouse(mouse) if matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) => {
                let act = wheel(&self.model, mouse.kind)?;
                self.frame = Frame::Stale;
                self.model.apply(act)
            }
            Event::Resize(..) => {
                self.frame = Frame::Stale;
                None
            }
            Event::FocusGained | Event::FocusLost | Event::Key(_) | Event::Mouse(_) | Event::Paste(_) => None,
        }
    }

    fn flush_engagement(&mut self, operator: &dyn Operator, mode: FlushMode) {
        let now = Instant::now();
        let events = match mode {
            FlushMode::Force => self.model.drain_all_engagement(now),
            FlushMode::Due => {
                let mut batch = self.model.take_immediate_engagement();
                batch.extend(self.model.take_due_engagement(now));
                batch
            }
        };
        if !events.is_empty()
            && let Err(message) = operator.perform(&Command::RecordEngagement(events))
        {
            self.model.notice = Some(Notice::warning(message));
            self.frame = Frame::Stale;
        }
    }

    fn perform(&mut self, command: &Command, operator: &dyn Operator) -> io::Result<()> {
        if *command == Command::ReadConfig {
            self.model.config_read(operator.config());
            self.frame = Frame::Stale;
            return Ok(());
        }
        let outcome = if matches!(command, Command::ReviseSpec { .. }) {
            self.suspended("Opening the spec in your editor. Save and quit to save the revision.", || {
                operator.perform(command)
            })?
        } else {
            operator.perform(command)
        };
        if let Err(message) = outcome {
            self.model.notice = Some(Notice::warning(message));
            self.frame = Frame::Stale;
        }
        Ok(())
    }

    fn composition(&self) -> Composition {
        let running = self.model.phase == Phase::Running;
        let has_open = running && self.model.feed.iter().any(|t| t.status == BoardStatus::Open);
        let polling = running && self.model.polling == DaemonPollingState::Polling;
        Composition {
            mode: self.look.mode,
            rule: if has_open { Shown::Yes } else { Shown::No },
            band: if polling { Shown::Yes } else { Shown::No },
        }
    }

    fn draw(&mut self) -> io::Result<()> {
        let size = self.terminal.size()?;
        let pixels = pane_pixels(size.width, size.height);
        self.look.cell = Cell {
            width: (pixels.0 / u32::from(size.width.max(1))).max(1),
            height: (pixels.1 / u32::from(size.height.max(1))).max(1),
        };
        let composition = self.composition();
        let (model, look, widget) = (&self.model, self.look, self.slot_widget.as_ref());
        let mut drawn = Drawn::default();
        self.terminal.draw(|frame| {
            drawn = view::draw(model, &look, &composition, widget, frame.area(), frame.buffer_mut());
        })?;
        let shows = drawn.shows;
        self.model.board_link_rect = drawn.board_link;
        self.model.thread_overflow = drawn.thread_overflow;
        self.model.prompt_width = usize::from(drawn.prompt_width);
        self.model.thread_back = self.model.thread_back.min(drawn.thread_overflow);
        self.frame = Frame::Current;
        if self.look.images == Images::Kitty {
            let wanted = (shows == Shown::Yes).then_some((composition, size.width, size.height));
            self.show_image(wanted, pixels)?;
        }
        Ok(())
    }

    fn show_image(&mut self, wanted: Option<(Composition, u16, u16)>, pixels: (u32, u32)) -> io::Result<()> {
        if self.shown == wanted {
            return Ok(());
        }
        let out = self.terminal.backend_mut();
        write!(out, "{}", kitty::delete())?;
        if let Some((composition, cols, rows)) = wanted {
            let (width, height) = image_size(pixels);
            write!(out, "{}", kitty::place(&composition.rgba(width, height), width, height, cols, rows))?;
        }
        out.flush()?;
        self.shown = wanted;
        Ok(())
    }

    fn release(&mut self) -> io::Result<()> {
        let mut out = io::stdout();
        if self.look.images == Images::Kitty {
            write!(out, "{}", kitty::delete())?;
        }
        execute!(out, DisableMouseCapture, LeaveAlternateScreen, cursor::Show)?;
        terminal::disable_raw_mode()
    }
}

/// Whether the screen still shows the model as it is. Nothing on screen reads the clock, so only a change to the
/// model or the pane makes the frame stale; the tick alone never does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frame {
    Current,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlushMode {
    Due,
    Force,
}

fn take() -> io::Result<()> {
    execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture, cursor::Hide)
}

impl Drop for Interface {
    fn drop(&mut self) {
        // The process is ending, and a terminal that cannot be restored leaves nothing to report the failure to.
        drop(self.release());
    }
}

fn pane_pixels(cols: u16, rows: u16) -> (u32, u32) {
    match terminal::window_size() {
        Ok(size) if size.width > 0 && size.height > 0 => (u32::from(size.width), u32::from(size.height)),
        _ => (u32::from(cols) * Cell::ASSUMED.width, u32::from(rows) * Cell::ASSUMED.height),
    }
}

fn image_size((width, height): (u32, u32)) -> (u32, u32) {
    let longest = width.max(height).max(1);
    if longest <= IMAGE_SIDE {
        return (width.max(1), height.max(1));
    }
    ((width * IMAGE_SIDE / longest).max(1), (height * IMAGE_SIDE / longest).max(1))
}

#[cfg(test)]
mod tests {
    use super::image_size;

    #[test]
    fn a_large_pane_is_scaled_to_the_image_side_and_keeps_its_shape() {
        // Setup
        let pane = (2190, 1460);

        // Execute
        let (width, height) = image_size(pane);

        // Assert
        assert_eq!(width, 1280);
        assert_eq!(height, 1460 * 1280 / 2190);
    }

    #[test]
    fn a_small_pane_keeps_its_own_size() {
        // Setup
        let pane = (640, 480);

        // Execute
        let size = image_size(pane);

        // Assert
        assert_eq!(size, (640, 480));
    }
}
