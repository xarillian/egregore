#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Bauhaus palette, Day/Night/Auto theme detection, and Kitty graphics protocol helpers for Egregore UI crates.

pub mod kitty;
pub mod palette;
pub mod probe;

pub use palette::{Mode, ModeChoice, Rgb};
pub use probe::{Images, Probe};
