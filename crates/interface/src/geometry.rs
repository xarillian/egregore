//! Where the composition's bar, rule, bands, and wordmark fall in a pane, and the text areas left around them.
//!
//! Lengths are integer milli-pixels, so the arithmetic needs no float casts. The proportions follow the Stair, columns
//! composition the operator chose: the wordmark climbs from the lower left at 45 degrees, the bar and rule run
//! above it across the whole pane, and the bands run below it and stop past its last letter.

/// Milli-pixels in a pixel.
pub(crate) const MILLI: i64 = 1000;
/// Parts per million in one, for the scale factor.
pub(crate) const PPM: i64 = 1_000_000;
/// Cosine of 45 degrees in parts per million.
const SQRT_HALF_PPM: i64 = 707_107;
/// Square root of two in parts per million.
const SQRT_TWO_PPM: i64 = 1_414_214;
/// Advance of "egregore" set in Dessau Bold at 92 pixels, in milli-pixels.
const WORD_ADVANCE: i64 = 449_880;
/// How far the wordmark's ascenders rise above its last letter's baseline at scale one, in milli-pixels.
const ASCENDER: i64 = 49_000;

/// The composition laid out in a pane of a given size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Geometry {
    /// Pane width and height in milli-pixels.
    pub(crate) width: i64,
    pub(crate) height: i64,
    /// Scale of the composition in parts per million.
    pub(crate) scale: i64,
    /// Left of the wordmark's baseline.
    pub(crate) word_x: i64,
    /// The diagonal `x + y` on which the wordmark's baseline lies.
    pub(crate) word_line: i64,
    /// Upper edge and thickness of the bar, as values of `x + y`.
    pub(crate) bar: i64,
    pub(crate) bar_thickness: i64,
    pub(crate) rule: i64,
    pub(crate) rule_thickness: i64,
    pub(crate) blue: i64,
    pub(crate) blue_thickness: i64,
    /// Where the bands end on the right.
    pub(crate) bands_end: i64,
}

/// A band between two diagonals `x + y = from` and `x + y = from + thickness`, cut at `left` and `right`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Band {
    pub(crate) from: i64,
    pub(crate) thickness: i64,
    pub(crate) left: i64,
    pub(crate) right: i64,
}

impl Band {
    /// Checks whether the point (`x`, `y`) in milli-pixels lies on the band.
    pub(crate) const fn holds(&self, x: i64, y: i64) -> bool {
        let diagonal = x + y;
        diagonal >= self.from && diagonal <= self.from + self.thickness && x >= self.left && x <= self.right
    }

    /// Returns how much of the pixel centred on (`x`, `y`) in milli-pixels lies on the band, from 0 to 255. The
    /// diagonal edges cross a pixel as a ramp rather than a step, so a band's 45 degree sides come out smooth.
    pub(crate) fn coverage(&self, x: i64, y: i64) -> u32 {
        let diagonal = x + y;
        let along = before_diagonal(self.from + self.thickness - diagonal) - before_diagonal(self.from - diagonal);
        let across = overlap(x, self.left, self.right);
        u32::try_from(along * across * 255 / (PPM * MILLI)).unwrap_or(0)
    }
}

/// Returns the millionths of a pixel that lie before the 45 degree diagonal `at` milli-pixels from its centre: the
/// quadratic ramp a diagonal edge leaves as it crosses one pixel.
const fn before_diagonal(at: i64) -> i64 {
    if at <= -MILLI {
        return 0;
    }
    if at >= MILLI {
        return PPM;
    }
    if at <= 0 {
        let inside = MILLI + at;
        inside * inside * PPM / (2 * MILLI * MILLI)
    } else {
        let outside = MILLI - at;
        PPM - outside * outside * PPM / (2 * MILLI * MILLI)
    }
}

/// Returns the milli-pixels of the pixel centred on `x` that lie between `left` and `right`.
const fn overlap(x: i64, left: i64, right: i64) -> i64 {
    let from = if x - MILLI / 2 > left { x - MILLI / 2 } else { left };
    let to = if x + MILLI / 2 < right { x + MILLI / 2 } else { right };
    let room = to - from;
    if room < 0 {
        0
    } else if room > MILLI {
        MILLI
    } else {
        room
    }
}

impl Geometry {
    /// Lays the composition out in a pane `width` by `height` pixels.
    pub(crate) fn new(width: u32, height: u32) -> Self {
        let (width, height) = (i64::from(width.max(1)) * MILLI, i64::from(height.max(1)) * MILLI);
        let span = WORD_ADVANCE * SQRT_HALF_PPM / PPM;
        let baseline_y = height * 95 / 100;
        let fit =
            (width * 42 / 100).min(height * 60 / 100).min((baseline_y - height * 5 / 100) * span / (span + ASCENDER));
        let scale = (fit.max(1) * PPM / span).max(1);
        let at = |pixels: i64| pixels * scale / MILLI;
        let word_x = width * 35 / 1000;
        let word_line = word_x + baseline_y;
        let bar = word_line - at(132);
        let word_end = word_x + span * scale / PPM;
        Self {
            width,
            height,
            scale,
            word_x,
            word_line,
            bar,
            bar_thickness: at(16) * SQRT_TWO_PPM / PPM,
            rule: bar + at(38),
            rule_thickness: at(7) * SQRT_TWO_PPM / PPM,
            blue: bar + at(192),
            blue_thickness: at(46) * SQRT_TWO_PPM / PPM,
            bands_end: word_end + width * 5 / 100,
        }
    }

    const fn far(&self) -> i64 {
        self.width + self.height
    }

    pub(crate) const fn bar_band(&self) -> Band {
        Band { from: self.bar, thickness: self.bar_thickness, left: -80 * MILLI, right: self.far() }
    }

    pub(crate) const fn rule_band(&self) -> Band {
        Band { from: self.rule, thickness: self.rule_thickness, left: -80 * MILLI, right: self.far() }
    }

    pub(crate) const fn blue_band(&self) -> Band {
        Band { from: self.blue, thickness: self.blue_thickness, left: -80 * MILLI, right: self.bands_end }
    }

    /// The Bauhaus Yellow band: thinner than the Bauhaus Blue band, below it, and a little shorter.
    pub(crate) const fn yellow_band(&self) -> Band {
        Band {
            from: self.blue + self.blue_thickness * 12 / 10,
            thickness: self.blue_thickness * 38 / 100,
            left: -80 * MILLI,
            right: self.bands_end * 9 / 10,
        }
    }

    /// Maps the point (`x`, `y`) in milli-pixels into the wordmark's own frame: distance along the baseline and
    /// below it, both in milli-pixels at scale one.
    pub(crate) const fn word_frame(&self, x: i64, y: i64) -> (i64, i64) {
        let (dx, dy) = (x - self.word_x, y - (self.word_line - self.word_x));
        let along = (dx - dy) * SQRT_HALF_PPM / PPM;
        let below = (dx + dy) * SQRT_HALF_PPM / PPM;
        (along * PPM / self.scale, below * PPM / self.scale)
    }
}

/// Cell size of the terminal in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cell {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl Cell {
    /// The cell size the mock was drawn at, for terminals that do not report pixels.
    pub(crate) const ASSUMED: Self = Self { width: 8, height: 17 };
}

/// The text areas of the pane, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Areas {
    /// The rectangle under the rule for the log and keys: its first row, first column, and width.
    pub(crate) log_row: u16,
    pub(crate) log_col: u16,
    pub(crate) log_width: u16,
    /// How many columns the queue may use from column `from` on `row` before it reaches the bar.
    bar: i64,
    cell: Cell,
}

impl Areas {
    /// Places the text areas around the composition in a pane of `cols` by `rows` cells. A tall pane keeps its log
    /// rectangle at least `min_log` columns wide.
    pub(crate) fn new(geometry: &Geometry, cell: Cell, cols: u16, rows: u16, min_log: u16) -> Self {
        let (cw, ch) = (i64::from(cell.width.max(1)) * MILLI, i64::from(cell.height.max(1)) * MILLI);
        let edge = geometry.rule + geometry.rule_thickness + 12 * MILLI;
        let first_row = |col: i64| ((edge - col * cw + ch - 1) / ch).max(1);
        let first = (geometry.bands_end + cw - 1) / cw + 2;
        let (cols_i, rows_i) = (i64::from(cols), i64::from(rows));
        let mut best = (first, 0);
        let mut col = first;
        while cols_i - col - 2 >= i64::from(min_log) {
            let area = (cols_i - col - 2) * (rows_i - 2 - first_row(col));
            if area > best.1 {
                best = (col, area);
            }
            col += 1;
        }
        let (col, _) = best;
        Self {
            log_row: clamp_u16(first_row(col)),
            log_col: clamp_u16(col),
            log_width: clamp_u16(cols_i - col - 2),
            bar: geometry.bar,
            cell,
        }
    }

    /// Returns how many columns of text fit on `row` from column `from` before the bar, with a margin.
    pub(crate) fn before_bar(&self, row: u16, from: u16) -> u16 {
        let (cw, ch) = (i64::from(self.cell.width.max(1)) * MILLI, i64::from(self.cell.height.max(1)) * MILLI);
        let room = (self.bar - 14 * MILLI - (i64::from(row) + 1) * ch) / cw - i64::from(from);
        clamp_u16(room)
    }
}

fn clamp_u16(value: i64) -> u16 {
    u16::try_from(value.max(0)).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use super::{Areas, Cell, Geometry};

    #[test]
    fn the_bar_runs_above_the_rule_and_the_bands_below_the_wordmark() {
        // Setup
        let pane = (1072, 1292);

        // Execute
        let geometry = Geometry::new(pane.0, pane.1);

        // Assert
        assert!(geometry.bar < geometry.rule, "{geometry:?}");
        assert!(geometry.rule < geometry.word_line, "{geometry:?}");
        assert!(geometry.word_line < geometry.blue, "{geometry:?}");
        assert!(geometry.yellow_band().from > geometry.blue + geometry.blue_thickness, "{geometry:?}");
        assert!(geometry.yellow_band().thickness < geometry.blue_thickness / 2, "{geometry:?}");
    }

    #[test]
    fn a_band_covers_half_a_pixel_on_each_diagonal_edge_and_all_of_it_between() {
        // Setup
        let geometry = Geometry::new(1072, 1292);
        let band = geometry.rule_band();
        let y = 500_500;
        let at = |diagonal: i64| band.coverage(diagonal - y, y);

        // Execute
        let (before, on, inside, after) = (
            at(band.from - 1000),
            at(band.from),
            at(band.from + band.thickness / 2),
            at(band.from + band.thickness + 1000),
        );

        // Assert
        assert_eq!((before, on, inside, after), (0, 127, 255, 0));
    }

    #[test]
    fn the_wordmark_origin_maps_to_the_start_of_the_baseline() {
        // Setup
        let geometry = Geometry::new(1072, 1292);

        // Execute
        let origin = geometry.word_frame(geometry.word_x, geometry.word_line - geometry.word_x);

        // Assert
        assert_eq!(origin, (0, 0));
    }

    #[test]
    fn the_log_sits_below_the_rule_and_right_of_the_bands() {
        // Setup
        let geometry = Geometry::new(143 * 8, 76 * 17);

        // Execute
        let areas = Areas::new(&geometry, Cell::ASSUMED, 143, 76, 72);

        // Assert
        let rule_bottom_at_log = (geometry.rule + geometry.rule_thickness) / 1000 - i64::from(areas.log_col) * 8;
        assert!(i64::from(areas.log_row) * 17 >= rule_bottom_at_log, "{areas:?}");
        assert!(i64::from(areas.log_col) * 8 * 1000 > geometry.bands_end, "{areas:?}");
        assert!(areas.log_width >= 60, "{areas:?}");
    }

    #[test]
    fn rows_lower_in_the_pane_have_less_room_before_the_bar() {
        // Setup
        let geometry = Geometry::new(143 * 8, 76 * 17);
        let areas = Areas::new(&geometry, Cell::ASSUMED, 143, 76, 72);

        // Execute
        let (high, low) = (areas.before_bar(4, 3), areas.before_bar(30, 3));

        // Assert
        assert!(high > low, "{high} {low}");
    }
}
