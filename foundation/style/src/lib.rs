#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Bauhaus palette, text styles, Day/Night/Auto theme detection, and Kitty graphics protocol helpers for Egregore UI crates.

pub mod kitty;
pub mod palette;
pub mod probe;
pub mod text;

pub use palette::{Mode, ModeChoice, Rgb};
pub use probe::{Images, Probe};
pub use text::TextStyles;
