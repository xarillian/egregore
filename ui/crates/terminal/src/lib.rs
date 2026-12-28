//! The terminal behind egregore's window.
//!
//! [`Vt`] takes the bytes a program writes and keeps the screen they describe. The grid and the
//! escape sequences come from Alacritty, and are now egregore's to change. The README says what
//! changed and why.

#![forbid(unsafe_code)]

mod cluster;
mod color;
mod gesture;
mod grid;
mod host;
mod index;
mod keys;
mod links;
mod mouse;
mod screen;
mod search;
mod selection;
mod term;
mod vt;

pub use color::{Rgb, Theme, contrast, is_graphic, readable};
pub use gesture::Select;
pub use host::{ClipboardWrites, SizeReporter};
pub use keys::{Key, KeyPress, Mods, OptionAsAlt};
pub use links::{LinkHit, LinkScan, Spans};
pub use mouse::{MouseAction, MouseButton, MouseEvent};
pub use screen::{Cell, Cursor, CursorShape, Underline};
pub use search::{SearchProgress, SearchSpan, SearchStep};
pub use vt::{CellPosition, Frame, Scrollbar, SelectionPositions, TextCell, TextRow, TextRows, Vt};
