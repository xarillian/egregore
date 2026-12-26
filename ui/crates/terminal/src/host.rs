//! What a program asks of the terminal's owner: replies to its queries, and the clipboard.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

const MAX_CLIPBOARD_BYTES: usize = 1 << 20;

/// Who tells the program that its terminal changed size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SizeReporter {
    #[default]
    Terminal,
    /// `hc` does, once for all the windows that show the terminal.
    Core,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClipboardWrites {
    #[default]
    Allowed,
    Refused,
}

/// A cell's size in device pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Default)]
pub struct Host {
    pub size_reporter: SizeReporter,
    pub clipboard_writes: ClipboardWrites,
    /// Unknown until the view has laid out its first cell.
    pub cell_size: Option<CellSize>,
    pub title_changed: bool,
    replies: String,
    /// The last text stored in the clipboard, and in the primary selection.
    clipboard: [Option<String>; 2],
}

impl Host {
    pub fn reply(&mut self, text: &str) {
        self.replies.push_str(text);
    }

    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies).into_bytes()
    }

    pub fn take_clipboard(&mut self) -> [Option<String>; 2] {
        std::mem::take(&mut self.clipboard)
    }

    /// Reports the size the way mode 2048 does.
    pub fn report_size(&mut self, rows: usize, columns: usize) {
        if self.size_reporter == SizeReporter::Core {
            return;
        }
        if let Some((height, width)) = self.pixels(rows, columns) {
            self.reply(&format!("\x1b[48;{rows};{columns};{height};{width}t"));
        }
    }

    pub fn reply_text_area_pixels(&mut self, rows: usize, columns: usize) {
        if let Some((height, width)) = self.pixels(rows, columns) {
            self.reply(&format!("\x1b[4;{height};{width}t"));
        }
    }

    fn pixels(&self, rows: usize, columns: usize) -> Option<(u64, u64)> {
        let cell = self.cell_size?;
        let rows = u64::try_from(rows).ok()?;
        let columns = u64::try_from(columns).ok()?;
        Some((rows * u64::from(cell.height), columns * u64::from(cell.width)))
    }

    /// Keeps the text of an OSC 52 write until the window takes it. Drops text that is too long or
    /// not UTF-8.
    pub fn store_clipboard(&mut self, target: u8, base64: &[u8]) {
        if self.clipboard_writes == ClipboardWrites::Refused {
            return;
        }
        let slot = match target {
            b'c' | b'0'..=b'7' => 0,
            // Only Linux has a primary selection.
            b'p' if cfg!(target_os = "linux") => 1,
            _ => return,
        };
        if base64::decoded_len_estimate(base64.len()) > MAX_CLIPBOARD_BYTES + 2 {
            return;
        }
        let Ok(bytes) = STANDARD.decode(base64) else { return };
        if bytes.len() > MAX_CLIPBOARD_BYTES {
            return;
        }
        if let Ok(text) = String::from_utf8(bytes) {
            self.clipboard[slot] = Some(text);
        }
    }
}
