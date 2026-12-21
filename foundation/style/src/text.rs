//! The text styles every egregore panel draws with.

use ratatui::style::{Modifier, Style};

use crate::palette::{BAUHAUS_RED, CONCRETE, Mode};

/// Text styles for one mode: ink on the ground, bold ink, quiet concrete grey, and Bauhaus red.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextStyles {
    pub ink: Style,
    pub bold: Style,
    pub quiet: Style,
    pub red: Style,
}

impl TextStyles {
    /// Returns the text styles for `mode`.
    #[must_use]
    pub const fn of(mode: Mode) -> Self {
        let ink = Style::new().fg(mode.ink().color());
        Self {
            ink,
            bold: ink.add_modifier(Modifier::BOLD),
            quiet: Style::new().fg(CONCRETE.color()),
            red: Style::new().fg(BAUHAUS_RED.color()),
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Modifier;

    use super::TextStyles;
    use crate::palette::{Mode, STUDIO_WHITE};

    #[test]
    fn night_text_is_studio_white_and_bold_text_keeps_that_ink() {
        // Setup
        let mode = Mode::Night;

        // Execute
        let styles = TextStyles::of(mode);

        // Assert
        assert_eq!(styles.ink.fg, Some(STUDIO_WHITE.color()));
        assert_eq!(styles.bold.fg, Some(STUDIO_WHITE.color()));
        assert!(styles.bold.add_modifier.contains(Modifier::BOLD));
    }
}
