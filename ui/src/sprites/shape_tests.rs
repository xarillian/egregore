//! Draws sprites without a display, and checks their pixels against what each character is defined to look like.

use gpui::prelude::*;
use gpui::{App, Bounds, Context, HeadlessAppContext, Window, canvas, div, point, px, rgb, size};

use crate::sprites::{RECORD, arc, dashes, lines, paint};

/// The headless platform draws two device pixels for each logical one.
const SCALE: i32 = 2;
/// The cell of most tests, in logical pixels. A light line in it is 1 wide, and a heavy one 2.
const CELL: (i32, i32) = (8, 16);
/// Logical pixels kept around each cell, to see what reaches past it.
const MARGIN: i32 = 2;
const LIT: u8 = 255;

/// The brightness of one drawn cell, by device pixel from its top left corner.
struct Picture {
    width: i32,
    height: i32,
    image: std::rc::Rc<image::RgbaImage>,
    left: i32,
}

impl Picture {
    /// Returns the brightness at (x, y), which may lie in the margin.
    fn at(&self, x: i32, y: i32) -> u8 {
        let (x, y) = (self.left + x, MARGIN * SCALE + y);
        self.image.get_pixel(u32::try_from(x).unwrap(), u32::try_from(y).unwrap()).0[0]
    }

    fn pixels(&self) -> impl Iterator<Item = (i32, i32)> + use<> {
        let (width, height) = (self.width, self.height);
        (0..height).flat_map(move |y| (0..width).map(move |x| (x, y)))
    }

    fn column(&self, x: i32) -> Vec<bool> {
        (0..self.height).map(|y| self.at(x, y) == LIT).collect()
    }

    fn row(&self, y: i32) -> Vec<bool> {
        (0..self.width).map(|x| self.at(x, y) == LIT).collect()
    }

    /// Draws the eight pixels each way around the center, where the arms of a box character meet.
    fn center(&self) -> String {
        let (x, y) = (self.width / 2 - 4, self.height / 2 - 4);
        let rows = (y..y + 8).map(|y| (x..x + 8).map(|x| if self.at(x, y) == LIT { '#' } else { '.' }).collect());
        rows.collect::<Vec<String>>().join("\n")
    }
}

struct Sprites {
    chars: Vec<char>,
    cell: (i32, i32),
}

impl Render for Sprites {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (chars, (w, h)) = (self.chars.clone(), self.cell);
        let draw = move |_, (), window: &mut Window, _: &mut App| {
            for (n, c) in chars.iter().enumerate() {
                let left = MARGIN + n as i32 * (w + 2 * MARGIN);
                let cell = Bounds::new(point(px(left as f32), px(MARGIN as f32)), size(px(w as f32), px(h as f32)));
                paint(&c.to_string(), cell, rgb(0xffffff).into(), window);
            }
        };
        div().size_full().bg(rgb(0)).child(canvas(|_, _, _| {}, draw).size_full())
    }
}

/// Draws each of `chars` in a cell of its own.
fn draw(chars: &[char], cell: (i32, i32)) -> Vec<Picture> {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        std::sync::Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    let mut pictures = Vec::new();
    for chars in chars.chunks(64) {
        let pitch = cell.0 + 2 * MARGIN;
        let area = size(px((pitch * chars.len() as i32) as f32), px((cell.1 + 2 * MARGIN) as f32));
        let sprites = Sprites { chars: chars.to_vec(), cell };
        let window = cx.open_window(area, |_, cx| cx.new(|_| sprites)).unwrap();
        let image = cx
            .update_window(window.into(), |_, window, cx| {
                assert_eq!(window.scale_factor(), SCALE as f32);
                let _ = window.draw(cx);
                std::rc::Rc::new(window.render_to_image().unwrap())
            })
            .unwrap();
        pictures.extend((0..chars.len() as i32).map(|n| Picture {
            width: cell.0 * SCALE,
            height: cell.1 * SCALE,
            image: image.clone(),
            left: (MARGIN + n * pitch) * SCALE,
        }));
    }
    pictures
}

fn draw_one(c: char, cell: (i32, i32)) -> Picture {
    draw(&[c], cell).remove(0)
}

/// Returns every box character made of straight, unbroken arms.
fn boxes() -> Vec<char> {
    ('\u{2500}'..='\u{257F}').filter(|&c| lines(c).is_some() && arc(c).is_none() && dashes(c).is_none()).collect()
}

/// Returns which of `length` pixels across an arm are lit: a light arm 2, a heavy one 4, and a double one two lines of
/// 2 with 2 between them.
fn across(arm: u8, length: i32) -> Vec<bool> {
    let lit = |from_center: i32| match arm {
        0 => false,
        1 => (-1..1).contains(&from_center),
        2 => (-2..2).contains(&from_center),
        _ => (-3..-1).contains(&from_center) || (1..3).contains(&from_center),
    };
    (0..length).map(|n| lit(n - length / 2)).collect()
}

#[test]
fn each_arm_of_a_box_character_runs_from_its_edge_to_the_center() {
    // Setup
    let chars = boxes();

    // Execute
    let pictures = draw(&chars, CELL);

    // Assert
    for (c, picture) in chars.iter().zip(&pictures) {
        let [up, right, down, left] = lines(*c).unwrap();
        let (w, h) = (picture.width, picture.height);
        for near in 0..w / 2 - 4 {
            assert_eq!(picture.column(near), across(left, h), "{c} left, column {near}");
            assert_eq!(picture.column(w - 1 - near), across(right, h), "{c} right, column {near} from the edge");
        }
        for near in 0..h / 2 - 4 {
            assert_eq!(picture.row(near), across(up, w), "{c} up, row {near}");
            assert_eq!(picture.row(h - 1 - near), across(down, w), "{c} down, row {near} from the edge");
        }
    }
}

#[test]
fn box_characters_that_mirror_each_other_are_drawn_as_mirror_images() {
    // Setup
    let chars = boxes();
    let with_arms = |arms: [u8; 4]| chars.iter().position(|&c| lines(c) == Some(arms));

    // Execute
    let pictures = draw(&chars, CELL);

    // Assert
    let mut mirrored = 0;
    for (c, picture) in chars.iter().zip(&pictures) {
        let [up, right, down, left] = lines(*c).unwrap();
        let (w, h) = (picture.width, picture.height);
        if let Some(other) = with_arms([up, left, down, right]) {
            assert!(
                picture.pixels().all(|(x, y)| picture.at(x, y) == pictures[other].at(w - 1 - x, y)),
                "{c} sideways"
            );
            mirrored += 1;
        }
        if let Some(other) = with_arms([down, right, up, left]) {
            assert!(picture.pixels().all(|(x, y)| picture.at(x, y) == pictures[other].at(x, h - 1 - y)), "{c} upended");
            mirrored += 1;
        }
    }
    assert_eq!(mirrored, 2 * chars.len(), "every box character has both mirror images");
}

#[test]
fn the_arms_of_a_box_character_close_where_they_meet() {
    // Setup
    let joins = [
        ('┌', ["........", "........", "........", "...#####", "...#####", "...##...", "...##...", "...##..."]),
        ('┏', ["........", "........", "..######", "..######", "..######", "..######", "..####..", "..####.."]),
        ('┼', ["...##...", "...##...", "...##...", "########", "########", "...##...", "...##...", "...##..."]),
        ('╆', ["...##...", "...##...", "..######", "########", "########", "..######", "..####..", "..####.."]),
        ('╔', ["........", ".#######", ".#######", ".##.....", ".##.....", ".##..###", ".##..###", ".##..##."]),
        ('╬', [".##..##.", "###..###", "###..###", "........", "........", "###..###", "###..###", ".##..##."]),
        ('╦', ["........", "########", "########", "........", "........", "###..###", "###..###", ".##..##."]),
        ('╒', ["........", "...#####", "...#####", "...##...", "...##...", "...#####", "...#####", "...##..."]),
        ('╓', ["........", "........", "........", ".#######", ".#######", ".##..##.", ".##..##.", ".##..##."]),
        ('╫', [".##..##.", ".##..##.", ".##..##.", "########", "########", ".##..##.", ".##..##.", ".##..##."]),
        ('╴', ["........", "........", "........", "####....", "####....", "........", "........", "........"]),
    ];

    for (c, center) in joins {
        // Execute
        let picture = draw_one(c, CELL);

        // Assert
        assert_eq!(picture.center(), center.join("\n"), "{c}");
    }
}

#[test]
fn dashes_are_even_within_a_cell_and_across_to_the_next() {
    for c in ('\u{2500}'..='\u{257F}').filter(|&c| dashes(c).is_some()) {
        // Setup
        let (count, heavy, horizontal) = dashes(c).unwrap();
        let cell = (24, 48);
        let light = 3 * SCALE;

        // Execute
        let picture = draw_one(c, cell);

        // Assert
        let along = if horizontal { picture.row(picture.height / 2) } else { picture.column(picture.width / 2) };
        let first = along.iter().position(|lit| *lit).unwrap() as i32;
        let across = if horizontal { picture.column(first) } else { picture.row(first) };
        let thickness = across.iter().filter(|lit| **lit).count() as i32;
        assert_eq!(thickness, if heavy { 2 * light } else { light }, "{c} thickness");
        let two_cells = [along.clone(), along.clone()].concat();
        let runs: Vec<(bool, usize)> = two_cells.chunk_by(|a, b| a == b).map(|run| (run[0], run.len())).collect();
        let inner = &runs[1..runs.len() - 1];
        let lengths = |lit: bool| inner.iter().filter(move |run| run.0 == lit).map(|run| run.1);
        assert_eq!(runs.iter().filter(|run| run.0).count(), 2 * usize::from(count), "{c} dashes in two cells");
        for lit in [true, false] {
            assert!(lengths(lit).max().unwrap() - lengths(lit).min().unwrap() <= 1, "{c}: {runs:?}");
        }
        assert_eq!(lengths(false).max().unwrap(), 6, "{c} gap");
        assert_eq!(along[0], !horizontal, "{c}: a vertical line starts at the top of its cell");
    }
}

#[test]
fn block_elements_fill_the_fraction_of_the_cell_they_are_named_for() {
    // Setup: the filled part of each block, in eighths of the cell from its top left corner.
    let full = [0, 0, 8, 8];
    let (upper_left, upper_right, lower_left, lower_right) = ([0, 0, 4, 4], [4, 0, 8, 4], [0, 4, 4, 8], [4, 4, 8, 8]);
    let mut blocks = vec![
        ('▀', vec![[0, 0, 8, 4]]),
        ('▐', vec![[4, 0, 8, 8]]),
        ('▔', vec![[0, 0, 8, 1]]),
        ('▕', vec![[7, 0, 8, 8]]),
        ('▖', vec![lower_left]),
        ('▗', vec![lower_right]),
        ('▘', vec![upper_left]),
        ('▙', vec![upper_left, lower_left, lower_right]),
        ('▚', vec![upper_left, lower_right]),
        ('▛', vec![upper_left, upper_right, lower_left]),
        ('▜', vec![upper_left, upper_right, lower_right]),
        ('▝', vec![upper_right]),
        ('▞', vec![upper_right, lower_left]),
        ('▟', vec![upper_right, lower_left, lower_right]),
        ('█', vec![full]),
    ];
    blocks.extend("▁▂▃▄▅▆▇".chars().zip(1..).map(|(c, n)| (c, vec![[0, 8 - n, 8, 8]])));
    blocks.extend("▏▎▍▌▋▊▉".chars().zip(1..).map(|(c, n)| (c, vec![[0, 0, n, 8]])));
    let chars: Vec<char> = blocks.iter().map(|(c, _)| *c).collect();

    // Execute
    let pictures = draw(&chars, CELL);

    // Assert
    for ((c, parts), picture) in blocks.iter().zip(&pictures) {
        for (x, y) in picture.pixels() {
            let (across, down) = (x * 8 / picture.width, y * 8 / picture.height);
            let filled =
                parts.iter().any(|[x0, y0, x1, y1]| (*x0..*x1).contains(&across) && (*y0..*y1).contains(&down));
            assert_eq!(picture.at(x, y), if filled { LIT } else { 0 }, "{c} at {x},{y}");
        }
    }
}

#[test]
fn shades_cover_the_whole_cell_a_quarter_half_and_three_quarters_bright() {
    for (c, brightness) in [('░', 64), ('▒', 128), ('▓', 191)] {
        // Execute
        let picture = draw_one(c, CELL);

        // Assert
        let off = picture.pixels().map(|(x, y)| picture.at(x, y).abs_diff(brightness)).max().unwrap();
        assert!(off <= 2, "{c} is off by {off}");
    }
}

#[test]
fn the_record_mark_is_a_centered_disc_as_large_as_the_cell_allows() {
    // Setup: a narrow cell limits the disc by its width, and a flat one by its height.
    for (cell, diameter) in [((8, 16), 10), ((16, 8), 8)] {
        // Execute
        let picture = draw_one(RECORD, cell);

        // Assert
        let (w, h) = (picture.width, picture.height);
        for (x, y) in picture.pixels() {
            let from_center = f64::from(2 * x + 1 - w).hypot(f64::from(2 * y + 1 - h)) / 2.0;
            let radius = f64::from(diameter) / 2.0;
            if from_center < radius - 1.0 {
                assert_eq!(picture.at(x, y), LIT, "{cell:?} inside at {x},{y}");
            } else if from_center > radius + 1.0 {
                assert_eq!(picture.at(x, y), 0, "{cell:?} outside at {x},{y}");
            }
        }
    }
}

/// The outline of a powerline shape, as what lies inside it. Coordinates run from 0 to 1 across and down the cell.
type Inside = fn(f64, f64) -> bool;

const POINTS_RIGHT: Inside = |x, y| x < 1.0 - (2.0 * y - 1.0).abs();
const POINTS_LEFT: Inside = |x, y| x > (2.0 * y - 1.0).abs();
const ROUND_RIGHT: Inside = |x, y| x < (1.0 - (2.0 * y - 1.0).powi(2)).max(0.0).sqrt();
const ROUND_LEFT: Inside = |x, y| x > 1.0 - (1.0 - (2.0 * y - 1.0).powi(2)).max(0.0).sqrt();

/// Returns whether the outline is within `reach` device pixels of (x, y), or the side of it that the pixel is on.
fn side(inside: Inside, picture: &Picture, (x, y): (i32, i32), reach: f64) -> Option<bool> {
    let at = |dx: f64, dy: f64| {
        inside(
            (f64::from(x) + 0.5 + dx) / f64::from(picture.width),
            (f64::from(y) + 0.5 + dy) / f64::from(picture.height),
        )
    };
    let here = at(0.0, 0.0);
    let around = [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-0.7, -0.7), (0.7, 0.7), (-0.7, 0.7), (0.7, -0.7)];
    around.iter().all(|(dx, dy)| at(dx * reach, dy * reach) == here).then_some(here)
}

#[test]
fn a_solid_powerline_shape_fills_one_side_of_its_outline() {
    // Setup
    let shapes: [(char, Inside); 8] = [
        ('\u{E0B0}', POINTS_RIGHT),
        ('\u{E0B2}', POINTS_LEFT),
        ('\u{E0B4}', ROUND_RIGHT),
        ('\u{E0B6}', ROUND_LEFT),
        ('\u{E0B8}', |x, y| y > x),
        ('\u{E0BA}', |x, y| y > 1.0 - x),
        ('\u{E0BC}', |x, y| y < 1.0 - x),
        ('\u{E0BE}', |x, y| y < x),
    ];

    for (c, inside) in shapes {
        // Execute
        let picture = draw_one(c, (16, 32));

        // Assert
        for (x, y) in picture.pixels() {
            if let Some(filled) = side(inside, &picture, (x, y), 2.0) {
                assert_eq!(picture.at(x, y), if filled { LIT } else { 0 }, "U+{:X} at {x},{y}", u32::from(c));
            }
        }
    }
}

#[test]
fn a_solid_powerline_shape_reaches_one_pixel_into_the_cell_beside_its_flat_edge() {
    // Setup
    let flat_edges = [('\u{E0B0}', -1, -1), ('\u{E0B4}', -1, -1), ('\u{E0B2}', 32, 1), ('\u{E0B6}', 32, 1)];

    for (c, beside, outward) in flat_edges {
        // Execute
        let picture = draw_one(c, (16, 32));

        // Assert
        let middle = picture.height / 2;
        assert_eq!(
            [picture.at(beside, middle), picture.at(beside + outward, middle)],
            [LIT, 0],
            "U+{:X}",
            u32::from(c)
        );
    }
}

#[test]
fn an_open_powerline_shape_draws_only_its_outline() {
    // Setup
    let shapes: [(char, Inside); 8] = [
        ('\u{E0B1}', POINTS_RIGHT),
        ('\u{E0B3}', POINTS_LEFT),
        ('\u{E0B5}', ROUND_RIGHT),
        ('\u{E0B7}', ROUND_LEFT),
        ('\u{E0B9}', |x, y| y > x),
        ('\u{E0BF}', |x, y| y > x),
        ('\u{E0BB}', |x, y| y > 1.0 - x),
        ('\u{E0BD}', |x, y| y > 1.0 - x),
    ];

    for (c, inside) in shapes {
        // Execute: a light line in this cell is 4 device pixels wide.
        let picture = draw_one(c, (16, 32));

        // Assert
        for y in 4..picture.height - 4 {
            for x in 0..picture.width {
                let near = side(inside, &picture, (x, y), 4.5).is_none();
                assert!(near || picture.at(x, y) == 0, "U+{:X} strays to {x},{y}", u32::from(c));
                let on = side(inside, &picture, (x, y), 0.8).is_none();
                assert!(!on || picture.at(x, y) == LIT, "U+{:X} breaks at {x},{y}", u32::from(c));
            }
        }
    }
}
