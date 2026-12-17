//! The maintainer's Bauhaus palette under the maintainer's names, and the day and night themes built from it.

use ratatui::style::Color;

/// One colour of the palette as red, green, and blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rgb(pub(crate) u8, pub(crate) u8, pub(crate) u8);

impl Rgb {
    pub(crate) const fn color(self) -> Color {
        Color::Rgb(self.0, self.1, self.2)
    }
}

pub(crate) const BAUHAUS_RED: Rgb = Rgb(0xC8, 0x30, 0x2A);
pub(crate) const BAUHAUS_YELLOW: Rgb = Rgb(0xE8, 0xC0, 0x18);
pub(crate) const BAUHAUS_BLUE: Rgb = Rgb(0x1E, 0x38, 0x78);
pub(crate) const CONCRETE: Rgb = Rgb(0x8A, 0x86, 0x80);
pub(crate) const STUDIO_WHITE: Rgb = Rgb(0xF5, 0xF2, 0xE8);
pub(crate) const BAUHAUS_BLACK: Rgb = Rgb(0x1A, 0x1A, 0x18);
pub(crate) const WORKSHOP_GOLD: Rgb = Rgb(0xC8, 0x96, 0x20);

/// Whether the interface draws Bauhaus Black ink on Studio White ground, or the reverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Day,
    Night,
}

impl Mode {
    /// Returns the colour of the ground.
    pub(crate) const fn ground(self) -> Rgb {
        match self {
            Self::Day => STUDIO_WHITE,
            Self::Night => BAUHAUS_BLACK,
        }
    }

    /// Returns the colour of text, the bar, and the wordmark.
    pub(crate) const fn ink(self) -> Rgb {
        match self {
            Self::Day => BAUHAUS_BLACK,
            Self::Night => STUDIO_WHITE,
        }
    }

    /// Picks the mode whose ground is closer to a terminal background of `rgb`.
    #[must_use]
    pub(crate) fn closest_to(rgb: (u8, u8, u8)) -> Self {
        let luma = 299 * u32::from(rgb.0) + 587 * u32::from(rgb.1) + 114 * u32::from(rgb.2);
        if luma >= 128_000 { Self::Day } else { Self::Night }
    }
}

#[cfg(test)]
mod tests {
    use super::Mode;

    #[test]
    fn a_light_background_picks_day_and_a_dark_one_picks_night() {
        // Setup
        let (light, dark) = ((0xF5, 0xF2, 0xE8), (0x1A, 0x1A, 0x18));

        // Execute
        let modes = (Mode::closest_to(light), Mode::closest_to(dark));

        // Assert
        assert_eq!(modes, (Mode::Day, Mode::Night));
    }
}
