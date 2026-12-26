//! The palette of one terminal: the theme's colors, and those a program put in their place.

use vte::ansi::{Color, NamedColor, Rgb as VteRgb};

use crate::color::{Rgb, Theme, extended_palette};

const FOREGROUND: usize = NamedColor::Foreground as usize;
const BACKGROUND: usize = NamedColor::Background as usize;
const CURSOR: usize = NamedColor::Cursor as usize;
const COUNT: usize = CURSOR + 1;

pub struct Colors {
    theme: Theme,
    overrides: [Option<Rgb>; COUNT],
    /// Counts the changes, so a reader knows when the rows it kept have old colors.
    revision: u64,
}

impl Colors {
    pub fn new(theme: &Theme) -> Self {
        Self { theme: theme.clone(), overrides: [None; COUNT], revision: 0 }
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn set_theme(&mut self, theme: Theme) {
        if self.theme != theme {
            self.theme = theme;
            self.revision += 1;
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Puts `color` at `index`, or the theme's color back.
    pub fn set(&mut self, index: usize, color: Option<VteRgb>) {
        let color = color.map(|VteRgb { r, g, b }| Rgb(r, g, b));
        if let Some(slot) = self.overrides.get_mut(index).filter(|slot| **slot != color) {
            *slot = color;
            self.revision += 1;
        }
    }

    pub fn reset(&mut self) {
        self.overrides = [None; COUNT];
        self.revision += 1;
    }

    /// The color at `index`: 0 to 255 is the palette, then the foreground, background, and cursor.
    pub fn at(&self, index: usize) -> Option<Rgb> {
        if let Some(color) = *self.overrides.get(index)? {
            return Some(color);
        }
        Some(match index {
            FOREGROUND => self.theme.fg,
            BACKGROUND => self.theme.bg,
            CURSOR => self.theme.cursor,
            _ => match self.theme.palette16.get(index) {
                Some(color) => *color,
                None => extended_palette(u8::try_from(index).ok()?),
            },
        })
    }

    pub fn foreground(&self) -> Rgb {
        self.overrides[FOREGROUND].unwrap_or(self.theme.fg)
    }

    pub fn background(&self) -> Rgb {
        self.overrides[BACKGROUND].unwrap_or(self.theme.bg)
    }

    pub fn cursor(&self) -> Rgb {
        self.overrides[CURSOR].unwrap_or(self.theme.cursor)
    }

    /// The color a cell asks for. `None` is the terminal's own foreground or background.
    pub fn resolve(&self, color: Color) -> Option<Rgb> {
        match color {
            Color::Spec(VteRgb { r, g, b }) => Some(Rgb(r, g, b)),
            Color::Indexed(index) => self.at(usize::from(index)),
            Color::Named(NamedColor::Foreground | NamedColor::Background) => None,
            Color::Named(name) => self.at(name as usize),
        }
    }
}
