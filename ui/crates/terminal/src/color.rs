//! Colors, and the theme that supplies a terminal's defaults.

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// WCAG relative luminance.
    fn luminance(self) -> f32 {
        let channel = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * channel(self.0) + 0.7152 * channel(self.1) + 0.0722 * channel(self.2)
    }
}

#[derive(Clone, PartialEq)]
pub struct Theme {
    pub fg: Rgb,
    pub bg: Rgb,
    pub cursor: Rgb,
    pub selection_bg: Rgb,
    pub palette16: [Rgb; 16],
    pub minimum_contrast: f32,
}

/// The WCAG contrast ratio of two colors, from 1 to 21.
pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (x, y) = (a.luminance(), b.luminance());
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `fg`, or near-white / near-black when it would vanish into `bg` and one of them reads better.
pub fn readable(fg: Rgb, bg: Rgb, minimum: f32) -> Rgb {
    if minimum <= 1.0 || contrast(fg, bg) >= minimum {
        return fg;
    }
    let (light, dark) = (Rgb(0xf2, 0xf2, 0xf4), Rgb(0x1b, 0x1b, 0x1e));
    let best = if contrast(light, bg) >= contrast(dark, bg) { light } else { dark };
    if contrast(best, bg) > contrast(fg, bg) { best } else { fg }
}

/// Whether `text` draws rather than writes: box drawing, blocks, braille, Powerline, legacy
/// computing symbols, and ⏺. Such a cell keeps its color however low the contrast is.
pub fn is_graphic(text: &str) -> bool {
    matches!(
        text.chars().next(),
        Some(
            '\u{2500}'..='\u{259f}'
            | '\u{2800}'..='\u{28ff}'
            | '\u{e0b0}'..='\u{e0d7}'
            | '\u{1fb00}'..='\u{1fbff}'
            | '\u{1cc00}'..='\u{1cebf}'
            | '\u{23fa}',
        )
    )
}

/// The colors 16 to 255 of the 256-color palette: a 6×6×6 cube, then 24 grays.
pub(crate) fn extended_palette(index: u8) -> Rgb {
    let Some(gray) = index.checked_sub(232) else {
        let cube = index.saturating_sub(16);
        let level = |step: u8| if step == 0 { 0 } else { 55 + step * 40 };
        return Rgb(level(cube / 36), level(cube / 6 % 6), level(cube % 6));
    };
    let level = 8 + gray * 10;
    Rgb(level, level, level)
}
