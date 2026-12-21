#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Herdr focus or peek notifications that point the operator at the aeon terminal when a `divining` thread waits on
//! them.

pub mod herdr;

pub use herdr::{HerdrBridge, HerdrFocusAction};
