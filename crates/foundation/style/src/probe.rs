//! Asks the terminal whether it shows Kitty images and what its background colour is, before the interface draws.

use std::io::{self, Read as _, Write as _};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::kitty;
use crate::palette::Rgb;

/// How long the interface waits for the terminal's answers. Every terminal answers the device attributes request, so
/// the wait ends early everywhere but on a terminal that answers nothing.
const PATIENCE: Duration = Duration::from_millis(800);

/// Whether the terminal shows Kitty images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Images {
    Kitty,
    TextOnly,
}

/// What the environment says shows this terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host<'a> {
    /// egregore's window, which draws no Kitty images.
    Window,
    /// The program `TERM_PROGRAM` names, when it is set.
    Program(Option<&'a str>),
}

/// What the terminal said about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    pub images: Images,
    /// The terminal's background colour, when it answered OSC 11.
    pub background: Option<Rgb>,
}

impl Probe {
    /// Reads the terminal's answers to the Kitty graphics query and OSC 11, ended by its answer to the primary device
    /// attributes request. herdr-core names Ghostty in `TERM_PROGRAM`, in Herdr's window and in egregore's. Herdr draws
    /// Kitty images, but answers no Kitty graphics query.
    #[must_use]
    pub fn parse(reply: &[u8], host: Host<'_>) -> Self {
        let text = String::from_utf8_lossy(reply);
        let images = match host {
            Host::Window => Images::TextOnly,
            Host::Program(Some("ghostty" | "kitty")) => Images::Kitty,
            Host::Program(_) if text.contains("\x1b_Gi=31;OK") => Images::Kitty,
            Host::Program(_) => Images::TextOnly,
        };
        Self { images, background: background(&text) }
    }
}

/// Sends the queries and reads the answers. The terminal must be in raw mode.
///
/// A reader thread takes stdin until the device attributes answer arrives. On a terminal that never answers, the
/// thread stays blocked and takes the next key pressed, a cost paid only where no answer ever comes.
///
/// # Errors
///
/// Returns an I/O error when the queries cannot be written.
pub fn ask(host: Host<'_>) -> io::Result<Probe> {
    let mut out = io::stdout();
    write!(out, "{}\x1b]11;?\x1b\\\x1b[c", kitty::QUERY)?;
    out.flush()?;
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut stdin = io::stdin();
        let mut byte = [0_u8; 1];
        let mut seen = Vec::new();
        while stdin.read(&mut byte).is_ok_and(|read| read == 1) {
            seen.push(byte[0]);
            if answered_attributes(&seen) {
                break;
            }
        }
        drop(send.send(seen));
    });
    // A terminal that answers nothing in time gets text and the day mode.
    let reply = receive.recv_timeout(PATIENCE).unwrap_or_else(|_silent| Vec::new());
    Ok(Probe::parse(&reply, host))
}

/// Checks whether `seen` ends with the answer to the primary device attributes request, `ESC [ ? ... c`.
fn answered_attributes(seen: &[u8]) -> bool {
    seen.ends_with(b"c")
        && seen.windows(3).rposition(|window| window == b"\x1b[?").is_some_and(|start| {
            seen.get(start + 3..seen.len() - 1)
                .is_some_and(|body| body.iter().all(|b| b.is_ascii_digit() || *b == b';'))
        })
}

/// Reads `ESC ] 11 ; rgb:RRRR/GGGG/BBBB` and keeps the high byte of each channel.
fn background(text: &str) -> Option<Rgb> {
    let start = text.find("]11;rgb:")? + "]11;rgb:".len();
    let rest = text.get(start..)?;
    let mut channels = rest
        .split(['/', '\x1b', '\x07'])
        .take(3)
        .map(|channel| channel.get(..2).and_then(|high| u8::from_str_radix(high, 16).ok()));
    Some(Rgb(channels.next()??, channels.next()??, channels.next()??))
}

#[cfg(test)]
mod tests {
    use super::{Host, Images, Probe, answered_attributes};
    use crate::palette::Rgb;

    #[test]
    fn a_terminal_that_answers_the_graphics_query_shows_images_and_reports_its_background() {
        // Setup
        let reply = b"\x1b_Gi=31;OK\x1b\\\x1b]11;rgb:f5f5/f2f2/e8e8\x1b\\\x1b[?62;22c";

        // Execute
        let probe = Probe::parse(reply, Host::Program(None));

        // Assert
        assert_eq!(probe, Probe { images: Images::Kitty, background: Some(Rgb(0xF5, 0xF2, 0xE8)) });
    }

    #[test]
    fn herdr_naming_ghostty_gets_images_though_it_answers_no_graphics_query() {
        // Setup
        let reply = b"\x1b]11;rgb:2828/2c2c/3434\x1b\\\x1b[?62;22c";

        // Execute
        let probe = Probe::parse(reply, Host::Program(Some("ghostty")));

        // Assert
        assert_eq!(probe, Probe { images: Images::Kitty, background: Some(Rgb(0x28, 0x2C, 0x34)) });
    }

    #[test]
    fn egregores_window_gets_text_though_herdr_core_names_ghostty_there() {
        // Setup
        let reply = b"\x1b]11;rgb:2828/2c2c/3434\x1b\\\x1b[?62;22c";

        // Execute
        let probe = Probe::parse(reply, Host::Window);

        // Assert
        assert_eq!(probe, Probe { images: Images::TextOnly, background: Some(Rgb(0x28, 0x2C, 0x34)) });
    }

    #[test]
    fn a_terminal_that_answers_only_device_attributes_gets_text() {
        // Setup
        let reply = b"\x1b[?1;2c";

        // Execute
        let probe = Probe::parse(reply, Host::Program(None));

        // Assert
        assert_eq!(probe, Probe { images: Images::TextOnly, background: None });
    }

    #[test]
    fn the_reader_stops_at_the_device_attributes_answer_and_not_at_a_c_inside_another_answer() {
        // Setup
        let inside_colour = b"\x1b]11;rgb:cccc/";
        let finished = b"\x1b]11;rgb:cccc/cccc/cccc\x1b\\\x1b[?62;c";

        // Execute
        let stops = (answered_attributes(inside_colour), answered_attributes(finished));

        // Assert
        assert_eq!(stops, (false, true));
    }
}
