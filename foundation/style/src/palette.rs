//! The maintainer's Bauhaus palette under the maintainer's names, and the day and night themes built from it.

use ratatui::style::Color;

/// One colour of the palette as red, green, and blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// Converts this colour into a Ratatui RGB colour.
    #[must_use]
    pub const fn color(self) -> Color {
        Color::Rgb(self.0, self.1, self.2)
    }
}

pub const BAUHAUS_RED: Rgb = Rgb(0xC8, 0x30, 0x2A);
pub const BAUHAUS_YELLOW: Rgb = Rgb(0xE8, 0xC0, 0x18);
pub const BAUHAUS_BLUE: Rgb = Rgb(0x1E, 0x38, 0x78);
pub const CONCRETE: Rgb = Rgb(0x8A, 0x86, 0x80);
pub const STUDIO_WHITE: Rgb = Rgb(0xF5, 0xF2, 0xE8);
pub const BAUHAUS_BLACK: Rgb = Rgb(0x1A, 0x1A, 0x18);
pub const WORKSHOP_GOLD: Rgb = Rgb(0xC8, 0x96, 0x20);

/// How an interface picks day or night.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeChoice {
    Day,
    Night,
    /// Day on a light terminal background and night on a dark one, as the terminal reports it. Day when it does not.
    Auto,
}

impl ModeChoice {
    /// Resolves this choice to day or night using the terminal's reported background colour, defaulting to day.
    #[must_use]
    pub fn resolve(self, background: Option<(u8, u8, u8)>) -> Mode {
        match self {
            Self::Day => Mode::Day,
            Self::Night => Mode::Night,
            Self::Auto => background.map_or(Mode::Day, Mode::closest_to),
        }
    }
}

/// Whether the interface draws Bauhaus Black ink on Studio White ground, or the reverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Day,
    Night,
}

impl Mode {
    /// Returns the colour of the ground.
    #[must_use]
    pub const fn ground(self) -> Rgb {
        match self {
            Self::Day => STUDIO_WHITE,
            Self::Night => BAUHAUS_BLACK,
        }
    }

    /// Returns the colour of text, the bar, and the wordmark.
    #[must_use]
    pub const fn ink(self) -> Rgb {
        match self {
            Self::Day => BAUHAUS_BLACK,
            Self::Night => STUDIO_WHITE,
        }
    }

    /// Picks the mode whose ground is closer to a terminal background of `rgb`.
    #[must_use]
    pub fn closest_to(rgb: (u8, u8, u8)) -> Self {
        let luma = 299 * u32::from(rgb.0) + 587 * u32::from(rgb.1) + 114 * u32::from(rgb.2);
        if luma >= 128_000 { Self::Day } else { Self::Night }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;

    use super::{BAUHAUS_RED, Mode, ModeChoice};

    #[test]
    fn a_light_background_picks_day_and_a_dark_one_picks_night() {
        // Setup
        let (light, dark) = ((0xF5, 0xF2, 0xE8), (0x1A, 0x1A, 0x18));

        // Execute
        let modes = (Mode::closest_to(light), Mode::closest_to(dark));

        // Assert
        assert_eq!(modes, (Mode::Day, Mode::Night));
    }

    #[test]
    fn mode_choice_resolves_explicit_modes_and_auto_with_or_without_background() {
        // Setup
        let light = Some((0xF5, 0xF2, 0xE8));
        let dark = Some((0x1A, 0x1A, 0x18));

        // Execute
        let resolved = (
            ModeChoice::Day.resolve(dark),
            ModeChoice::Night.resolve(light),
            ModeChoice::Auto.resolve(light),
            ModeChoice::Auto.resolve(dark),
            ModeChoice::Auto.resolve(None),
        );

        // Assert
        assert_eq!(resolved, (Mode::Day, Mode::Night, Mode::Day, Mode::Night, Mode::Day));
    }

    #[test]
    fn rgb_converts_to_matching_ratatui_color() {
        // Setup
        let rgb = BAUHAUS_RED;

        // Execute
        let color = rgb.color();

        // Assert
        assert_eq!(color, Color::Rgb(0xC8, 0x30, 0x2A));
    }
}
