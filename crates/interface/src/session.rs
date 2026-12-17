//! Owns the terminal while the interface runs: enters it, draws each change, reads keys, and hands it back.

use std::io::{self, Write as _};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use egregore_domain::ports::DaemonPollingState;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::crossterm::{cursor, execute};

use crate::composition::{Composition, Shown};
use crate::geometry::Cell;
use crate::keys::action;
use crate::kitty;
use crate::model::{Awaiting, Command, Model, Phase, StepState, Update};
use crate::palette::Mode;
use crate::probe::{self, Images};
use crate::queue::Kind;
use crate::view::{self, Look};

/// How often the interface looks for keys and updates.
const TICK: Duration = Duration::from_millis(200);
/// The longest side of the composition image in pixels. The terminal scales it to the pane, so a smaller image
/// costs a little sharpness and saves most of the bytes sent on each resize.
// Herdr scales the image to the pane, so a long side of 1280 keeps the wordmark sharp on a full 1440p window.
const IMAGE_SIDE: u32 = 1280;

/// How the interface picks day or night.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeChoice {
    Day,
    Night,
    /// Day on a light terminal background and night on a dark one, as the terminal reports it. Day when it does not.
    Auto,
}

/// What the interface needs to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub mode: ModeChoice,
}

/// Carries out what the maintainer asks for in the interface.
pub trait Operator {
    /// Performs `command`.
    ///
    /// # Errors
    ///
    /// Returns a message for the maintainer when the command fails.
    fn perform(&self, command: &Command) -> Result<(), String>;

    /// Records in the daemon log that `item` began waiting on the maintainer. The log's line comes back as an update.
    ///
    /// # Errors
    ///
    /// Returns a message for the maintainer when the daemon log cannot be written.
    fn awaiting(&self, item: &Awaiting) -> Result<(), String>;

    /// Returns the machine config's text for the config view.
    ///
    /// # Errors
    ///
    /// Returns a message for the maintainer when the config cannot be read.
    fn config(&self) -> Result<String, String>;
}

/// The interface, holding the terminal from `enter` until it is dropped.
#[derive(Debug)]
pub struct Interface {
    terminal: DefaultTerminal,
    model: Model,
    look: Look,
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
        let probe = probe::ask()?;
        let mode = match settings.mode {
            ModeChoice::Day => Mode::Day,
            ModeChoice::Night => Mode::Night,
            ModeChoice::Auto => probe.background.map_or(Mode::Day, Mode::closest_to),
        };
        take()?;
        let terminal = ratatui::Terminal::new(ratatui::backend::CrosstermBackend::new(io::stdout()))?;
        let look = Look { mode, images: probe.images, cell: Cell::ASSUMED };
        let mut interface = Self { terminal, model: Model::new(), look, shown: None };
        interface.draw()?;
        Ok(interface)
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

    /// Names the demiurge's terminal on the status line.
    pub fn name_demiurge(&mut self, terminal: &str) {
        terminal.clone_into(&mut self.model.demiurge);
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

    /// Hands the terminal back while `work` runs, after printing `notice`, so a program such as a password manager
    /// can ask the maintainer something. Takes the terminal again afterwards.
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

    /// Runs the interface until the maintainer stops it or `keep_running` turns false: draws each update from
    /// `updates` and carries out each key's command through `operator`. Startup, stamped `time`, is over when it
    /// is called.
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
        while keep_running() {
            while let Ok(update) = updates.try_recv() {
                self.model.update(update);
            }
            for item in self.model.take_arrivals() {
                if let Err(failure) = operator.awaiting(&item) {
                    self.model.notice = Some(failure);
                }
            }
            self.draw()?;
            if !event::poll(TICK)? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            let Some(command) = action(&self.model, key).and_then(|action| self.model.apply(action)) else {
                continue;
            };
            if command == Command::Stop {
                return Ok(());
            }
            self.perform(&command, operator)?;
        }
        Ok(())
    }

    fn perform(&mut self, command: &Command, operator: &dyn Operator) -> io::Result<()> {
        if *command == Command::ReadConfig {
            self.model.config_read(operator.config());
            return Ok(());
        }
        let outcome = if matches!(command, Command::ReviseSpec { .. }) {
            self.suspended("Opening the spec in your editor. Save and quit to approve the revision.", || {
                operator.perform(command)
            })?
        } else {
            operator.perform(command)
        };
        if let Err(message) = outcome {
            self.model.notice = Some(message);
        }
        Ok(())
    }

    fn composition(&self) -> Composition {
        let running = self.model.phase == Phase::Running;
        let decision_waits = running && self.model.queue.count(Kind::Decision) > 0;
        let polling = running && self.model.polling == DaemonPollingState::Polling;
        Composition {
            mode: self.look.mode,
            rule: if decision_waits { Shown::Yes } else { Shown::No },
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
        let (model, look) = (&self.model, self.look);
        let mut shows = Shown::No;
        self.terminal.draw(|frame| shows = view::draw(model, &look, &composition, frame.area(), frame.buffer_mut()))?;
        if self.look.images == Images::Kitty {
            let wanted = (shows == Shown::Yes).then_some((composition, size.width, size.height));
            self.show_image(wanted, pixels)?;
        }
        Ok(())
    }

    /// Replaces the image with `wanted`, the composition over that many columns and rows, or removes it for `None`.
    /// Sends nothing while the image already shown is the one wanted.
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
        execute!(out, LeaveAlternateScreen, cursor::Show)?;
        terminal::disable_raw_mode()
    }
}

/// Takes the alternate screen and hides the cursor.
fn take() -> io::Result<()> {
    execute!(io::stdout(), EnterAlternateScreen, cursor::Hide)
}

impl Drop for Interface {
    fn drop(&mut self) {
        // The process is ending, and a terminal that cannot be restored leaves nothing to report the failure to.
        drop(self.release());
    }
}

/// Returns the pane's size in pixels, as the terminal reports it, or as cells of the assumed size.
fn pane_pixels(cols: u16, rows: u16) -> (u32, u32) {
    match terminal::window_size() {
        Ok(size) if size.width > 0 && size.height > 0 => (u32::from(size.width), u32::from(size.height)),
        _ => (u32::from(cols) * Cell::ASSUMED.width, u32::from(rows) * Cell::ASSUMED.height),
    }
}

/// Scales the pane's pixel size so its longer side is at most `IMAGE_SIDE`.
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
