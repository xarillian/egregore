//! Paints the composition: the ground, the bar, the Bauhaus Red rule while a decision waits, the wordmark, the Bauhaus
//! Blue band, and the Bauhaus Yellow band while egregore polls.

use crate::geometry::{Geometry, PPM};
use egregore_style::palette::{BAUHAUS_BLUE, BAUHAUS_RED, BAUHAUS_YELLOW, Mode, Rgb};

/// Milli-pixels in a pixel, so the composition's coverage needs no float arithmetic.
const MILLI_PIXEL: i64 = 1000;
/// Offsets from a pixel's centre to the centres of the four by four grid its coverage samples the wordmark on.
const TAPS: [i64; 4] = [-375, -125, 125, 375];
/// How far, in milli-pixels of the wordmark's own frame at scale one, one of those samples lies from the pixel's
/// centre: the corner of the tap grid, which is the pixel's diagonal.
const TAP_REACH: i64 = 530;

/// "egregore" in Dessau Bold at 184 pixels, one alpha byte per pixel, rendered from the font the mock used.
const WORDMARK: Mask =
    Mask { coverage: include_bytes!("../assets/wordmark.alpha"), size: (908, 141), origin: (4, 98), density: 2 };

/// The wordmark's mask: one coverage byte per pixel, the mask's size in pixels, the mask pixel the wordmark's baseline
/// origin sits on, and mask pixels per pixel of the 92 pixel size the geometry measures the wordmark at.
#[derive(Debug, Clone, Copy)]
struct Mask {
    coverage: &'static [u8],
    size: (i64, i64),
    origin: (i64, i64),
    density: i64,
}

impl Mask {
    /// Returns the coverage where the wordmark frame puts (`along`, `below`) in milli-pixels, blended between the four
    /// mask pixels around that point, so the letters keep the font's soft edges at any size. Pixels off the mask cover
    /// nothing.
    fn alpha(&self, along: i64, below: i64) -> u32 {
        let (left, part_along) = split(self.origin.0 * MILLI_PIXEL + along * self.density);
        let (top, part_below) = split(self.origin.1 * MILLI_PIXEL + below * self.density);
        let weight = |offsets: (i64, i64)| {
            let along_weight = if offsets.0 == 0 { MILLI_PIXEL - part_along } else { part_along };
            let below_weight = if offsets.1 == 0 { MILLI_PIXEL - part_below } else { part_below };
            along_weight * below_weight
        };
        let total: i64 = [(0, 0), (1, 0), (0, 1), (1, 1)]
            .into_iter()
            .map(|(dx, dy)| i64::from(self.pixel(left + dx, top + dy)) * weight((dx, dy)))
            .sum();
        u32::try_from(total / (MILLI_PIXEL * MILLI_PIXEL)).unwrap_or(u32::MAX)
    }

    /// Returns the mask's coverage of one of its own pixels, or `0` off the mask.
    fn pixel(&self, x: i64, y: i64) -> u8 {
        if !(0..self.size.0).contains(&x) || !(0..self.size.1).contains(&y) {
            return 0;
        }
        usize::try_from(y * self.size.0 + x).ok().and_then(|at| self.coverage.get(at)).copied().unwrap_or(0)
    }

    /// Checks whether the wordmark frame's point (`along`, `below`) in milli-pixels lies near enough to the mask that a
    /// pixel centred there could cover any of it. A pixel's samples stay within its own corners and each blend reads one
    /// mask pixel past a sample, so most of the composition lies out of reach and needs no sampling.
    fn within_reach(&self, geometry: &Geometry, along: i64, below: i64) -> bool {
        let reach = (TAP_REACH + MILLI_PIXEL) * PPM / geometry.scale + MILLI_PIXEL / self.density;
        let across = MILLI_PIXEL / self.density;
        along >= -self.origin.0 * across - reach
            && along <= (self.size.0 - self.origin.0) * across + reach
            && below >= -self.origin.1 * across - reach
            && below <= (self.size.1 - self.origin.1) * across + reach
    }
}

/// Whether a part of the composition that reports state is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shown {
    Yes,
    No,
}

/// The composition in one state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Composition {
    pub(crate) mode: Mode,
    /// The Bauhaus Red rule, shown while a decision waits.
    pub(crate) rule: Shown,
    /// The Bauhaus Yellow band, shown while egregore polls.
    pub(crate) band: Shown,
}

impl Composition {
    /// Returns the colour of the bars and bands at (`x`, `y`) in milli-pixels, or `None` on bare ground. The wordmark
    /// is left out, since only the image draws it.
    pub(crate) fn band_at(&self, geometry: &Geometry, x: i64, y: i64) -> Option<Rgb> {
        self.above_word(geometry, x, y).or_else(|| self.under_word(geometry, x, y))
    }

    /// The bands drawn over the wordmark, for a terminal that shows no image.
    fn above_word(&self, geometry: &Geometry, x: i64, y: i64) -> Option<Rgb> {
        if self.band == Shown::Yes && geometry.yellow_band().holds(x, y) {
            return Some(BAUHAUS_YELLOW);
        }
        geometry.blue_band().holds(x, y).then_some(BAUHAUS_BLUE)
    }

    /// The bar and rule, drawn under the wordmark, for a terminal that shows no image.
    fn under_word(&self, geometry: &Geometry, x: i64, y: i64) -> Option<Rgb> {
        if self.rule == Shown::Yes && geometry.rule_band().holds(x, y) {
            return Some(BAUHAUS_RED);
        }
        geometry.bar_band().holds(x, y).then_some(self.mode.ink())
    }

    /// Paints one pixel. The bar and the rule are drawn under the wordmark, and the blue and yellow bands over it,
    /// each blended by how much of the pixel it covers so its edges come out smooth.
    fn pixel(&self, geometry: &Geometry, x: i64, y: i64) -> Rgb {
        let mut colour = blend(self.mode.ground(), self.mode.ink(), geometry.bar_band().coverage(x, y));
        if self.rule == Shown::Yes {
            colour = blend(colour, BAUHAUS_RED, geometry.rule_band().coverage(x, y));
        }
        colour = blend(colour, self.mode.ink(), wordmark_coverage(geometry, x, y));
        colour = blend(colour, BAUHAUS_BLUE, geometry.blue_band().coverage(x, y));
        if self.band == Shown::Yes {
            colour = blend(colour, BAUHAUS_YELLOW, geometry.yellow_band().coverage(x, y));
        }
        colour
    }

    /// Paints the composition as `width` by `height` RGBA pixels, with bare ground transparent so the cells' own
    /// colours show through it.
    pub(crate) fn rgba(&self, width: u32, height: u32) -> Vec<u8> {
        let geometry = Geometry::new(width, height);
        let mut pixels =
            Vec::with_capacity(usize::try_from(width).unwrap_or(0) * usize::try_from(height).unwrap_or(0) * 4);
        for row in 0..i64::from(height) {
            for col in 0..i64::from(width) {
                let colour = self.pixel(&geometry, col * 1000 + 500, row * 1000 + 500);
                let alpha = if colour == self.mode.ground() { 0 } else { 0xFF };
                pixels.extend_from_slice(&[colour.0, colour.1, colour.2, alpha]);
            }
        }
        pixels
    }
}

/// Returns how much of the pixel centred on (`x`, `y`) the wordmark covers, from 0 to 255: the average of the sixteen
/// samples of the mask that fill the pixel, each blended between mask pixels.
fn wordmark_coverage(geometry: &Geometry, x: i64, y: i64) -> u32 {
    let (along, below) = geometry.word_frame(x, y);
    if !WORDMARK.within_reach(geometry, along, below) {
        return 0;
    }
    let mut total = 0;
    for dy in TAPS {
        for dx in TAPS {
            let (along, below) = geometry.word_frame(x + dx, y + dy);
            total += WORDMARK.alpha(along, below);
        }
    }
    total / u32::try_from(TAPS.len() * TAPS.len()).unwrap_or(1)
}

/// Splits a position in milli-pixels into the pixel before it and how far it lies into the next one.
fn split(at: i64) -> (i64, i64) {
    let pixel = at.div_euclid(MILLI_PIXEL);
    (pixel, at - pixel * MILLI_PIXEL)
}

/// Returns `over` laid onto `under` by how much of the pixel it covers, `alpha` from 0 to 255.
fn blend(under: Rgb, over: Rgb, alpha: u32) -> Rgb {
    let mix = |a: u8, b: u8| {
        let mixed = (u32::from(a) * (255 - alpha) + u32::from(b) * alpha) / 255;
        u8::try_from(mixed).unwrap_or(u8::MAX)
    };
    Rgb(mix(under.0, over.0), mix(under.1, over.1), mix(under.2, over.2))
}

#[cfg(test)]
mod tests {
    use super::{Composition, Mask, Shown, WORDMARK};
    use crate::geometry::Geometry;
    use egregore_style::palette::{BAUHAUS_BLUE, BAUHAUS_RED, BAUHAUS_YELLOW, Mode, Rgb, STUDIO_WHITE};

    fn pixel(pixels: &[u8], width: u32, at: (i64, i64)) -> Rgb {
        let index = usize::try_from((at.1 * i64::from(width) + at.0) * 4).unwrap_or(0);
        Rgb(pixels[index], pixels[index + 1], pixels[index + 2])
    }

    /// Returns a pixel on the middle diagonal of a band, as low in a pane `height` milli-pixels tall as it stays on
    /// screen.
    fn inside(from: i64, thickness: i64, height: i64) -> (i64, i64) {
        let middle = from + thickness / 2;
        let y = (height - 1000).min(middle - 1000);
        ((middle - y) / 1000, y / 1000)
    }

    #[test]
    fn the_wordmark_mask_holds_one_byte_per_pixel() {
        // Setup
        let expected = WORDMARK.size.0 * WORDMARK.size.1;

        // Execute
        let actual = i64::try_from(WORDMARK.coverage.len()).unwrap_or(0);

        // Assert
        assert_eq!(actual, expected);
    }

    #[test]
    fn the_mask_blends_between_the_pixels_around_a_point() {
        // Setup
        let mask = Mask { coverage: &[0, 255, 255, 0], size: (2, 2), origin: (0, 0), density: 1 };

        // Execute
        let (left, halfway, right, corner) =
            (mask.alpha(0, 0), mask.alpha(500, 0), mask.alpha(1000, 0), mask.alpha(1500, 1000));

        // Assert
        assert_eq!((left, halfway, right, corner), (0, 127, 255, 0));
    }

    #[test]
    fn the_mask_covers_nothing_beyond_its_own_pixels() {
        // Setup
        let mask = Mask { coverage: &[255; 4], size: (2, 2), origin: (0, 0), density: 1 };

        // Execute
        let (before, inside, after) = (mask.alpha(-1000, 0), mask.alpha(500, 500), mask.alpha(2000, 500));

        // Assert
        assert_eq!((before, inside, after), (0, 255, 0));
    }

    #[test]
    fn a_pixel_far_from_the_wordmark_leaves_the_ground_showing() {
        // Setup
        let (width, height) = (1072, 1292);
        let geometry = Geometry::new(width, height);
        let (along, below) = geometry.word_frame(10_000, 10_000);

        // Execute
        let near = WORDMARK.within_reach(&geometry, along, below);

        // Assert
        assert!(!near, "{geometry:?}");
    }

    #[test]
    fn the_rule_and_the_yellow_band_show_only_when_their_state_holds() {
        // Setup
        let (width, height) = (400, 480);
        let geometry = Geometry::new(width, height);
        let rule = geometry.rule_band();
        let yellow = geometry.yellow_band();
        let shown = Composition { mode: Mode::Day, rule: Shown::Yes, band: Shown::Yes };
        let hidden = Composition { mode: Mode::Day, rule: Shown::No, band: Shown::No };

        // Execute
        let (on, off) = (shown.rgba(width, height), hidden.rgba(width, height));

        // Assert
        let at_rule = inside(rule.from, rule.thickness, geometry.height);
        let at_yellow = inside(yellow.from, yellow.thickness, geometry.height);
        assert_eq!(pixel(&on, width, at_rule), BAUHAUS_RED);
        assert_eq!(pixel(&off, width, at_rule), STUDIO_WHITE);
        assert_eq!(pixel(&on, width, at_yellow), BAUHAUS_YELLOW);
        assert_eq!(pixel(&off, width, at_yellow), STUDIO_WHITE);
    }

    #[test]
    fn the_blue_band_shows_in_every_state() {
        // Setup
        let (width, height) = (400, 480);
        let geometry = Geometry::new(width, height);
        let blue = geometry.blue_band();
        let quiet = Composition { mode: Mode::Night, rule: Shown::No, band: Shown::No };

        // Execute
        let pixels = quiet.rgba(width, height);

        // Assert
        assert_eq!(pixel(&pixels, width, inside(blue.from, blue.thickness, geometry.height)), BAUHAUS_BLUE);
    }
    #[test]
    fn bare_ground_is_transparent_and_everything_painted_on_it_is_opaque() {
        // Setup
        let composition = Composition { mode: Mode::Night, rule: Shown::Yes, band: Shown::Yes };

        // Execute
        let pixels = composition.rgba(320, 240);

        // Assert
        let ground = Mode::Night.ground();
        let (mut clear, mut opaque) = (0, 0);
        for px in pixels.chunks(4) {
            let is_ground = Rgb(px[0], px[1], px[2]) == ground;
            assert_eq!(px[3], if is_ground { 0 } else { 0xFF });
            if is_ground { clear += 1 } else { opaque += 1 }
        }
        assert!(clear > 0 && opaque > 0, "{clear} clear, {opaque} opaque");
    }
}
