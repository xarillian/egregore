//! The Bauhaus palette every drawing of the graph shares. Red and yellow carry meaning; blue, studio white and
//! concrete hold the structure; black and gold are accents.

use serde::Serialize;

/// Something is wrong: an issue held by one outside the project, or a cycle.
pub(super) const RED: &str = "#C8302A";
/// An issue someone has started.
pub(super) const YELLOW: &str = "#E8C018";
/// A finished issue.
pub(super) const BLUE: &str = "#1E3878";
/// Stage rules and other hairlines.
pub(super) const CONCRETE: &str = "#8A8680";
/// The ground of a light view and the ink of a dark one.
pub(super) const STUDIO_WHITE: &str = "#F5F2E8";
/// The ink of a light view, the ground of a dark one, and the bar each key sits on.
pub(super) const BLACK: &str = "#1A1A18";
/// The chain traced from the issue under the pointer.
pub(super) const GOLD: &str = "#C89620";

/// The palette by name, for a view that draws the graph itself.
#[derive(Debug, Serialize)]
pub(super) struct Palette {
    red: &'static str,
    yellow: &'static str,
    blue: &'static str,
    concrete: &'static str,
    studio_white: &'static str,
    black: &'static str,
    gold: &'static str,
}

pub(super) const PALETTE: Palette = Palette {
    red: RED,
    yellow: YELLOW,
    blue: BLUE,
    concrete: CONCRETE,
    studio_white: STUDIO_WHITE,
    black: BLACK,
    gold: GOLD,
};
