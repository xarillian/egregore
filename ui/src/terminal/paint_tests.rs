//! Paints whole terminals without a display, and checks where each thing on the screen lands.

use super::*;
use gpui::{HeadlessAppContext, Quad};
use std::borrow::Cow;
// Named, so it takes precedence over `gpui::test` from the glob above.
use std::prelude::v1::test;

const PANE: (f32, f32) = (240.0, 160.0);
const COLS: u16 = 12;
const ROWS: u16 = 4;

struct Pane {
    grid: Rc<RefCell<Grid>>,
    focused: bool,
}

impl Render for Pane {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (grid, focused) = (self.grid.clone(), self.focused);
        canvas(|_, _, _| {}, move |bounds, _, window, cx| paint_grid(bounds, &grid, focused, None, window, cx))
            .size_full()
    }
}

/// A painted terminal. Lengths are in device pixels.
struct Painting {
    quads: Vec<Quad>,
    curls: Vec<gpui::Bounds<gpui::ScaledPixels>>,
    image: image::RgbaImage,
    grid: Rc<RefCell<Grid>>,
    origin: (f32, f32),
    cell: (f32, f32),
    metrics: CellMetrics,
    scale: f32,
}

type Rect = [f32; 4];

fn edges(b: gpui::Bounds<gpui::ScaledPixels>) -> Rect {
    [b.left().as_f32(), b.top().as_f32(), b.right().as_f32(), b.bottom().as_f32()]
}

impl Painting {
    /// Returns the edges of every quad in `color`, from the top left to the bottom right.
    fn quads_in(&self, color: Hsla) -> Vec<Rect> {
        let mut quads: Vec<Rect> =
            self.quads.iter().filter(|quad| quad.background == color.into()).map(|quad| edges(quad.bounds)).collect();
        quads.sort_by(|a, b| (a[1], a[0]).partial_cmp(&(b[1], b[0])).unwrap());
        // GPUI splits a quad with a border or round corners into parts with the bounds of the whole.
        quads.dedup();
        quads
    }

    fn pixel(&self, x: f32, y: f32) -> Rgb {
        let [r, g, b, _] = self.image.get_pixel(x as u32, y as u32).0;
        Rgb(r, g, b)
    }

    /// Returns the edges of the cells from column `from` up to `to` in `row`.
    fn cells(&self, from: u16, to: u16, row: u16) -> Rect {
        let x = |column: u16| (self.origin.0 + self.cell.0 * f32::from(column)).round();
        let y = |row: u16| (self.origin.1 + self.cell.1 * f32::from(row)).round();
        [x(from), y(row), x(to), y(row + 1)]
    }

    /// Returns the edges of a line across those cells, `offset` below their top.
    fn line(&self, from: u16, to: u16, row: u16, offset: Pixels, thickness: Pixels) -> Rect {
        let [left, top, right, _] = self.cells(from, to, row);
        let top = top + f32::from(offset) * self.scale;
        [left, top, right, top + f32::from(thickness) * self.scale]
    }
}

/// Paints a `COLS` by `ROWS` terminal after `prepare` writes to it.
fn paint_after(focused: bool, prepare: impl FnOnce(&mut Grid)) -> Painting {
    let platform = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(crate::settings::DEFAULT_FONT));
    TextSystem::new(platform.clone())
        .add_fonts(vec![
            Cow::Borrowed(include_bytes!("../../assets/fonts/JetBrainsMono-Variable.ttf")),
            Cow::Borrowed(crate::settings::SYMBOLS_FONT_FILE),
        ])
        .unwrap();
    let mut cx = HeadlessAppContext::with_platform(platform, Arc::new(()), gpui_platform::current_headless_renderer);
    let window = cx
        .open_window(size(px(PANE.0), px(PANE.1)), |window, cx| {
            let view = cx.new(|cx| TerminalView::attach(crate::hc::offline(), "t1".into(), (COLS, ROWS), cx));
            let grid = view.read(cx).grid.clone();
            grid.borrow_mut().fit(COLS, ROWS, cell_size(window), window.scale_factor());
            prepare(&mut grid.borrow_mut());
            cx.new(|_| Pane { grid, focused })
        })
        .unwrap();
    cx.update_window(window.into(), |view, window, cx| {
        let _ = window.draw(cx);
        let grid = view.downcast::<Pane>().unwrap().read(cx).grid.clone();
        let scale = window.scale_factor();
        let (origin, cell) = (grid.borrow().origin, grid.borrow().cell);
        Painting {
            quads: window.painted_quads(),
            curls: window.painted_underlines().iter().map(|underline| underline.bounds).collect(),
            image: window.render_to_image().unwrap(),
            grid,
            origin: (f32::from(origin.x) * scale, f32::from(origin.y) * scale),
            cell: (f32::from(cell.width) * scale, f32::from(cell.height) * scale),
            metrics: cell_metrics(window),
            scale,
        }
    })
    .unwrap()
}

fn paint_bytes(bytes: &str) -> Painting {
    paint_after(true, |grid| grid.vt.write(bytes.as_bytes()))
}

fn ansi(index: usize) -> Hsla {
    hsla(vt::theme().palette16[index])
}

fn cursor_color() -> Hsla {
    hsla(vt::theme().cursor)
}

#[track_caller]
fn assert_near(actual: &[Rect], expected: &[Rect]) {
    let near = |a: &Rect, b: &Rect| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.51);
    assert!(
        actual.len() == expected.len() && actual.iter().zip(expected).all(|(a, b)| near(a, b)),
        "painted {actual:?}, expected {expected:?}"
    );
}

#[test]
fn the_rows_sit_in_the_middle_of_the_height_the_padding_leaves() {
    // Execute
    let painting = paint_bytes("");

    // Assert
    let (pad_x, pad_y) = pad();
    let above = painting.origin.1 / painting.scale - pad_y;
    let below = PANE.1 - pad_y - (painting.origin.1 + painting.cell.1 * f32::from(ROWS)) / painting.scale;
    assert_eq!(painting.origin.0 / painting.scale, pad_x);
    assert!(above > 1.0 && (below - above).abs() <= 1.0, "{above} above, {below} below");
}

#[test]
fn a_run_of_one_background_is_one_quad_over_exactly_its_cells() {
    // Execute
    let painting = paint_bytes("\r\n  \x1b[41mabc\x1b[42md\x1b[0m\r\n\x1b[41me");

    // Assert
    assert_near(&painting.quads_in(ansi(1)), &[painting.cells(2, 5, 1), painting.cells(0, 1, 2)]);
    assert_near(&painting.quads_in(ansi(2)), &[painting.cells(5, 6, 1)]);
}

#[test]
fn text_is_drawn_inside_its_own_cells_in_its_own_color() {
    // Execute
    let painting = paint_bytes("\x1b[?25l\r\n   \x1b[31mMM");

    // Assert
    let red = vt::theme().palette16[1];
    let [left, top, right, bottom] = painting.cells(3, 5, 1);
    let mut inside = [0, 0];
    for (x, y, pixel) in painting.image.enumerate_pixels() {
        let close = pixel.0[0].abs_diff(red.0) < 8 && pixel.0[1].abs_diff(red.1) < 8 && pixel.0[2].abs_diff(red.2) < 8;
        let (x, y) = (x as f32, y as f32);
        if close {
            assert!((left..right).contains(&x) && (top..bottom).contains(&y), "text strays to {x},{y}");
            inside[usize::from(x >= left + painting.cell.0)] += 1;
        }
    }
    assert!(inside.iter().all(|pixels| *pixels > 20), "both letters are drawn: {inside:?}");
}

#[test]
fn a_single_underline_and_a_strike_span_their_text_as_lines_of_the_fonts_thickness() {
    // Execute
    let painting = paint_bytes("\r\n \x1b[31m\x1b[4mab\x1b[0m \x1b[32m\x1b[9mcd");

    // Assert
    let m = painting.metrics;
    assert_near(&painting.quads_in(ansi(1)), &[painting.line(1, 3, 1, m.underline, m.underline_thickness)]);
    assert_near(&painting.quads_in(ansi(2)), &[painting.line(4, 6, 1, m.strike, m.strike_thickness)]);
}

#[test]
fn a_double_underline_leaves_its_own_thickness_open_between_two_lines() {
    // Execute
    let painting = paint_bytes("\r\n \x1b[31m\x1b[4:2mab");

    // Assert
    let quads = painting.quads_in(ansi(1));
    let [upper, lower] = quads.as_slice() else { panic!("two lines, not {quads:?}") };
    let thickness = f32::from(painting.metrics.underline_thickness) * painting.scale;
    let cells = painting.cells(1, 3, 1);
    for line in [upper, lower] {
        assert_eq!([line[0], line[2]], [cells[0], cells[2]]);
        assert_eq!(line[3] - line[1], thickness);
    }
    assert_eq!(lower[1] - upper[3], thickness);
    assert!(lower[3] <= cells[3], "both lines stay in the row");
}

#[test]
fn a_curly_underline_is_one_wave_across_its_text_within_the_row() {
    // Execute
    let painting = paint_bytes("\r\n \x1b[31m\x1b[4:3mab");

    // Assert
    let [wave] = painting.curls.as_slice() else { panic!("one wave, not {:?}", painting.curls) };
    let (wave, cells) = (edges(*wave), painting.cells(1, 3, 1));
    let above =
        (f32::from(painting.metrics.underline) - f32::from(painting.metrics.underline_thickness)) * painting.scale;
    assert_eq!([wave[0], wave[2]], [cells[0], cells[2]]);
    assert!(wave[3] <= cells[3] && wave[1] <= cells[1] + above, "{wave:?} in {cells:?}");
    assert!(wave[1] > cells[1] + painting.cell.1 / 2.0, "a wave is under the text: {wave:?}");
}

#[test]
fn a_dotted_underline_repeats_round_dots_evenly_from_cell_to_cell() {
    // Execute
    let painting = paint_bytes("\r\n \x1b[31m\x1b[4:4mab");

    // Assert
    let dots = painting.quads_in(ansi(1));
    let cells = painting.cells(1, 3, 1);
    let thickness = f32::from(painting.metrics.underline_thickness) * painting.scale;
    assert!(dots.len() >= 2 && dots.len().is_multiple_of(2), "each cell has the same dots: {dots:?}");
    let pitch = (cells[2] - cells[0]) / dots.len() as f32;
    for (n, dot) in dots.iter().enumerate() {
        let (width, height) = (dot[2] - dot[0], dot[3] - dot[1]);
        assert!((width - height).abs() <= 1.0 && width > thickness && width < pitch, "{dot:?}");
        let center = (dot[0] + dot[2]) / 2.0;
        assert!((center - (cells[0] + pitch * (n as f32 + 0.5))).abs() <= 1.0, "dot {n} is off its place: {dots:?}");
        let middle = painting.line(1, 3, 1, painting.metrics.underline, painting.metrics.underline_thickness);
        assert!(((dot[1] + dot[3]) - (middle[1] + middle[3])).abs() <= 2.0 && dot[3] <= cells[3], "{dot:?}");
    }
    let mut round = painting.quads.iter().filter(|quad| quad.background == ansi(1).into());
    assert!(round.all(|dot| dot.corner_radii.top_left.as_f32() * 2.0 >= dot.bounds.size.height.as_f32()));
}

#[test]
fn a_dashed_underline_repeats_a_dash_of_a_third_of_the_cell_and_joins_the_next_cell() {
    // Execute
    let painting = paint_bytes("\r\n \x1b[31m\x1b[4:5mab");

    // Assert
    let dash = (painting.cell.0 / 3.0).floor() + 1.0;
    let expected: Vec<Rect> = [1, 2]
        .into_iter()
        .flat_map(|column| {
            let line =
                painting.line(column, column + 1, 1, painting.metrics.underline, painting.metrics.underline_thickness);
            [[line[0], line[1], line[0] + dash, line[3]], [line[0] + 2.0 * dash, line[1], line[2], line[3]]]
        })
        .collect();
    assert_near(&painting.quads_in(ansi(1)), &expected);
}

#[test]
fn a_focused_cursor_covers_its_cell_or_marks_the_edge_its_shape_names() {
    for (shape, wide) in [(2, false), (2, true), (4, false), (4, true), (6, false)] {
        // Execute
        let text = if wide { "\u{754c}" } else { "b" };
        let painting = paint_bytes(&format!("\x1b[{shape} q\r\na{text}\x1b[2;2H"));

        // Assert
        let columns = if wide { 2 } else { 1 };
        let [left, top, right, bottom] = painting.cells(1, 1 + columns, 1);
        let two = 2.0 * painting.scale;
        let expected = match shape {
            2 => [left, top, right, bottom],
            4 => [left, bottom - two, right, bottom],
            _ => [left, top, left + two, bottom],
        };
        assert_near(&painting.quads_in(cursor_color()), &[expected]);
    }
}

#[test]
fn a_block_cursor_draws_its_letter_in_the_background_color() {
    // Execute
    let painting = paint_bytes("\x1b[2 q\r\naM\x1b[2;2H");

    // Assert
    let background = vt::theme().bg;
    let [left, top, right, bottom] = painting.cells(1, 2, 1).map(|edge| edge as u32);
    let letter = (left..right)
        .flat_map(|x| (top..bottom).map(move |y| (x, y)))
        .filter(|&(x, y)| painting.image.get_pixel(x, y).0[..3] == [background.0, background.1, background.2])
        .count();
    assert!(letter > 20, "{letter} pixels of the letter");
}

#[test]
fn a_cursor_out_of_focus_is_an_outline_of_its_cell() {
    // Execute
    let painting = paint_after(false, |grid| grid.vt.write(b"\x1b[2 q\r\na\x1b[2;2H"));

    // Assert
    let [left, top, right, bottom] = painting.cells(1, 2, 1);
    let (cursor, background) = (vt::theme().cursor, vt::theme().bg);
    let (x, y) = ((left + right) / 2.0, (top + bottom) / 2.0);
    for (x, y) in [(left, y), (right - 1.0, y), (x, top), (x, bottom - 1.0)] {
        assert_eq!(painting.pixel(x, y), cursor, "the outline at {x},{y}");
    }
    for (x, y) in [(left - 1.0, y), (right, y), (x, bottom), (left + 3.0, top + 3.0)] {
        assert_eq!(painting.pixel(x, y), background, "beside the outline at {x},{y}");
    }
}

#[test]
fn composed_text_covers_the_cells_at_the_cursor_and_is_underlined() {
    // Execute
    let painting = paint_after(true, |grid| {
        grid.vt.write(b"\x1b[?25l\r\n \x1b[41mxxxxx\x1b[2;3H");
        grid.marked = Some("nih".into());
    });

    // Assert
    let theme = vt::theme();
    let last = |color| *painting.quads_in(hsla(color)).last().unwrap();
    let m = painting.metrics;
    let covered = last(theme.bg);
    let text_width = covered[2] - covered[0];
    assert_eq!(covered[..2], painting.cells(2, 3, 1)[..2]);
    assert_eq!(covered[3], painting.cells(2, 3, 1)[3]);
    assert!((text_width / painting.cell.0 - 3.0).abs() < 0.2, "three letters wide: {covered:?}");
    let line = painting.line(2, 3, 1, m.underline, m.underline_thickness);
    assert_near(&[last(theme.fg)], &[[line[0], line[1], covered[2], line[3]]]);
}

#[test]
fn the_input_method_is_told_the_cell_of_a_hidden_cursor() {
    // Execute
    let painting = paint_bytes("\x1b[?25l\r\n\r\nabcd");

    // Assert
    let at = painting.grid.borrow().cursor_at.unwrap();
    let expected = painting.cells(4, 5, 2).map(|edge| edge / painting.scale);
    assert_near(&[[at.left(), at.top(), at.right(), at.bottom()].map(f32::from)], &[expected]);
}

#[test]
fn every_search_match_is_highlighted_and_the_selected_one_more_strongly() {
    // Execute
    let painting = paint_after(true, |grid| {
        grid.vt.write(b"foo foo\r\n foo");
        grid.vt.start_search("foo");
        while grid.vt.progress_search() {}
        grid.vt.search_navigate(vt::SearchStep::Next);
    });

    // Assert
    let accent = crate::settings::color("accent");
    let selected = painting.quads_in(accent.opacity(0.55));
    let others = painting.quads_in(accent.opacity(0.28));
    let matches = [painting.cells(0, 3, 0), painting.cells(4, 7, 0), painting.cells(1, 4, 1)];
    let [chosen] = selected.as_slice() else { panic!("one selected match, not {selected:?}") };
    assert!(matches.contains(chosen), "{chosen:?}");
    let rest: Vec<Rect> = matches.into_iter().filter(|found| found != chosen).collect();
    assert_near(&others, &rest);
}

#[test]
fn a_hovered_link_is_underlined_in_its_texts_color_on_every_row_it_wraps_over() {
    // Execute
    let painting = paint_after(true, |grid| {
        grid.vt.write(b"go \x1b[31mhttps://a.b/c/d\x1b[0m");
        grid.link_spans = vec![(0, 3, 11), (1, 0, 5), (9, 0, 5)];
    });

    // Assert
    let m = painting.metrics;
    let lines =
        [(3, 12, 0), (0, 6, 1)].map(|(from, to, row)| painting.line(from, to, row, m.underline, m.underline_thickness));
    assert_near(&painting.quads_in(ansi(1)), &lines);
}

#[test]
fn selected_cells_are_painted_over_other_backgrounds() {
    // Execute
    let painting = paint_after(true, |grid| {
        grid.vt.write(b"\r\n\x1b[41mabcdef");
        grid.vt
            .select_at(Some(vt::CellPosition { row: 1, col: 2 }), Some(vt::CellPosition { row: 1, col: 3 }), "cell")
            .unwrap();
    });

    // Assert
    let selection = hsla(vt::theme().selection_bg);
    assert_near(&painting.quads_in(selection), &[painting.cells(2, 4, 1)]);
    let y = painting.cells(0, 1, 1)[1];
    let colors = [1, 2, 3, 4].map(|column| painting.pixel(painting.cells(column, column + 1, 1)[0], y));
    let (selected, red) = (vt::theme().selection_bg, vt::theme().palette16[1]);
    assert_eq!(colors, [red, selected, selected, red]);
}

#[test]
fn the_scroll_thumb_shows_the_viewports_share_of_the_history() {
    // Setup: twenty rows, of which the last four are on the screen.
    let output = "\r\n".repeat(19);
    for (scrolled_to, top) in [(16, 0.8), (0, 0.0), (8, 0.4)] {
        // Execute
        let painting = paint_after(true, |grid| {
            grid.vt.write(output.as_bytes());
            grid.vt.scroll_to_row(scrolled_to);
        });

        // Assert
        let grid = painting.grid.borrow();
        let (thumb, track) = (grid.thumb.unwrap(), grid.track.unwrap());
        let height = f32::from(grid.cell.height) * f32::from(ROWS);
        assert!((f32::from(track.size.height) - height).abs() < 0.01);
        assert!((f32::from(track.top()) * painting.scale - painting.origin.1).abs() < 0.01);
        assert_eq!((thumb.left(), thumb.right()), (track.left(), track.right()), "the whole lane grabs the thumb");
        let length = f32::from(thumb.size.height) / height;
        assert!(length >= 0.2, "{length}");
        let travelled = f32::from(thumb.top() - track.top()) / (height * (1.0 - length));
        assert!((travelled - top / 0.8).abs() < 0.01, "at row {scrolled_to}: {travelled}");

        let color = crate::settings::color("muted");
        let [rail] = painting.quads_in(color.opacity(0.35))[..] else { panic!("one rail") };
        let [bar] = painting.quads_in(color)[..] else { panic!("one thumb, not {:?}", painting.quads_in(color)) };
        assert!(((rail[0] + rail[2]) - (bar[0] + bar[2])).abs() <= 1.0, "the thumb is centered on its rail");
        assert_eq!(bar[2] - bar[0], 4.0 * painting.scale);
        let lane = [track.left(), thumb.top(), track.right(), thumb.bottom()].map(|v| f32::from(v) * painting.scale);
        assert!(
            bar[0] >= lane[0] && bar[2] <= lane[2] && (bar[1] - lane[1]).abs() < 1.0 && (bar[3] - lane[3]).abs() < 1.0
        );
    }
}

#[test]
fn nothing_scrolls_without_history_on_the_alternate_screen_or_in_four_columns() {
    // Setup
    let output = "\r\n".repeat(19);
    let screens: [(&str, u16, Option<&str>); 4] = [
        ("history", COLS, None),
        ("no history", COLS, Some("")),
        ("alternate", COLS, Some("\x1b[?1049h")),
        ("narrow", 4, None),
    ];

    for (name, cols, extra) in screens {
        // Execute
        let painting = paint_after(true, |grid| {
            grid.vt.resize(cols, ROWS, 8, 18);
            if extra != Some("") {
                grid.vt.write(output.as_bytes());
            }
            grid.vt.write(extra.unwrap_or_default().as_bytes());
        });

        // Assert
        let grid = painting.grid.borrow();
        assert_eq!((grid.thumb.is_some(), grid.track.is_some()), (name == "history", name == "history"), "{name}");
    }
}

#[test]
fn a_programs_bars_reach_the_edges_of_the_pane_on_the_alternate_screen() {
    // Execute
    let painting = paint_after(true, |grid| {
        grid.vt.write(b"\x1b[?1049h\x1b[41m\x1b[2K\x1b[2;1H\x1b[42m\x1b[2K\x1b[3;1H\x1b[2K\x1b[4;1H\x1b[44m\x1b[2K");
        grid.padding = Some(ProgramPadding { choice: Some(Some(vt::theme().palette16[2])), background: None });
    });

    // Assert
    let (width, height) = painting.image.dimensions();
    let pixel = |x: u32, y: u32| painting.image.get_pixel(x, y).0[..3].to_vec();
    let color = |index: usize| {
        let c = vt::theme().palette16[index];
        vec![c.0, c.1, c.2]
    };
    let row = |row: u16| ((painting.cells(0, 1, row)[1] + painting.cells(0, 1, row)[3]) / 2.0) as u32;
    for x in [0, 1, width / 2, width - 1] {
        assert_eq!(pixel(x, 0), color(1), "above the red bar at {x}");
        assert_eq!(pixel(x, height - 1), color(4), "below the blue bar at {x}");
        for (y, index) in [(row(0), 1), (row(1), 2), (row(2), 2), (row(3), 4)] {
            assert_eq!(pixel(x, y), color(index), "beside a row at {x},{y}");
        }
    }
}

#[test]
fn a_changed_row_is_redrawn_and_an_unchanged_one_is_kept() {
    // Setup
    let painting = paint_bytes("one\r\ntwo");
    let kept = |grid: &Grid| grid.painted.iter().map(|(row, ..)| Rc::as_ptr(row)).collect::<Vec<_>>();
    let before = kept(&painting.grid.borrow());

    // Execute
    painting.grid.borrow_mut().vt.write(b"!");
    let frame = painting.grid.borrow_mut().vt.frame();

    // Assert
    let after: Vec<_> = frame.rows.iter().map(Rc::as_ptr).collect();
    assert_eq!(before.len(), usize::from(ROWS));
    assert_eq!([before[0] == after[0], before[1] == after[1]], [true, false]);
}

struct Hatched {
    pane: Bounds<Pixels>,
    content: Bounds<Pixels>,
}

impl Render for Hatched {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (pane, content) = (self.pane, self.content);
        div()
            .size_full()
            .bg(rgb(0))
            .child(canvas(|_, _, _| {}, move |_, (), window, _| paint_size_hatch(pane, content, window)).size_full())
    }
}

#[test]
fn the_part_of_a_pane_the_terminal_leaves_unused_is_hatched_every_ten_pixels() {
    // Setup
    let bounds = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    let pane = bounds(6.0, 4.0, 100.0, 80.0);
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );

    for (content, right, below) in [
        (bounds(6.0, 4.0, 63.0, 47.0), true, true),
        (bounds(6.0, 4.0, 100.0, 47.0), false, true),
        (bounds(6.0, 4.0, 63.0, 80.0), true, false),
        (pane, false, false),
    ] {
        // Execute
        let window = cx.open_window(size(px(112.0), px(90.0)), |_, cx| cx.new(|_| Hatched { pane, content })).unwrap();
        let (image, lines) = cx
            .update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
                let border = crate::settings::color("border").into();
                let lines = window.painted_quads().into_iter().filter(|quad| quad.background == border);
                (
                    window.render_to_image().unwrap(),
                    lines.map(|quad| edges(quad.bounds).map(|edge| edge / 2.0)).collect(),
                )
            })
            .unwrap();

        // Assert
        let mut borders: Vec<Rect> = Vec::new();
        if right {
            borders.push([69.0, 4.0, 70.0, if below { 51.0 } else { 84.0 }]);
        }
        if below {
            borders.push([6.0, 51.0, if right { 70.0 } else { 106.0 }, 52.0]);
        }
        assert_near(
            &{
                let lines: Vec<Rect> = lines;
                lines
            },
            &borders,
        );
        let lit = |x: i32, y: i32| image.get_pixel(x as u32, y as u32).0[0] > 0;
        let unused = |x: i32, y: i32| {
            (12..212).contains(&x) && (8..168).contains(&y) && ((right && x >= 138) || (below && y >= 102))
        };
        for (x, y) in (0..224).flat_map(|x| (0..180).map(move |y| (x, y))) {
            assert!(unused(x, y) || !lit(x, y), "hatched outside the unused part at {x},{y}");
        }
        // Along a row clear of the borders, a stripe crosses every 20 device pixels, 1 to the left for each row down.
        let (y, from) = if below { (150, 14) } else { (100, 142) };
        if right || below {
            let stripes: Vec<i32> = (from..210).filter(|&x| lit(x, y) && !lit(x - 1, y)).collect();
            assert!(stripes.len() >= 3 && stripes.windows(2).all(|pair| pair[1] - pair[0] == 20), "{stripes:?}");
            assert!(stripes.iter().all(|x| lit(x - 4, y + 4) || lit(x - 3, y + 4)), "{stripes:?}");
            assert!(
                stripes
                    .iter()
                    .all(|x| ((x - 12) + (y - 8)).rem_euclid(20) >= 17 || ((x - 12) + (y - 8)).rem_euclid(20) <= 2),
                "one phase in both parts: {stripes:?}"
            );
        }
    }
}

#[test]
fn a_hovered_right_to_left_link_is_underlined_where_its_letters_show() {
    // Setup
    let original = crate::settings::get();
    crate::settings::set(crate::settings::Settings { terminal_rtl: true, ..(*original).clone() });

    // Execute: the second and third of five letters show in the third and fourth cell.
    let painting = paint_after(true, |grid| {
        grid.vt.write("\x1b[31mאבגדה".as_bytes());
        grid.link_spans = vec![(0, 1, 2)];
    });
    crate::settings::set((*original).clone());

    // Assert
    let m = painting.metrics;
    assert_near(&painting.quads_in(ansi(1)), &[painting.line(2, 4, 0, m.underline, m.underline_thickness)]);
}

#[test]
fn an_icon_from_the_bundled_font_is_centered_or_starts_at_its_cell() {
    for icon in ['\u{f07b}', '\u{f0b3a}', '\u{f0bb6}', '\u{f0f61}'] {
        // Execute: a letter after the icon leaves it one cell, a space leaves it two.
        let painting = paint_bytes(&format!("\x1b[?25l\r\n  \x1b[31m{icon}\x1b[0mM\r\n  \x1b[31m{icon}"));

        // Assert
        let background = vt::theme().bg;
        let ink = |row: u16, columns: u16| {
            let [_, top, _, bottom] = painting.cells(0, 1, row);
            let [_, _, right, _] = painting.cells(2, 2 + columns, row);
            let inked = |x: u32| (top as u32..bottom as u32).any(|y| painting.pixel(x as f32, y as f32) != background);
            let columns: Vec<u32> = (0..right as u32).filter(|&x| inked(x)).collect();
            (*columns.first().unwrap() as f32, *columns.last().unwrap() as f32 + 1.0)
        };
        let [cell_left, _, cell_right, _] = painting.cells(2, 3, 1);
        let (left, right) = ink(1, 1);
        assert!(((left + right) - (cell_left + cell_right)).abs() <= 3.0, "{icon:?} from {left} to {right}");
        let (left, right) = ink(2, 2);
        let centered = ((left + right) - (cell_left + cell_right)).abs() <= 3.0;
        assert!(centered || (left - cell_left).abs() <= 1.5, "{icon:?} from {left}, its cell from {cell_left}");
    }
}

/// Draws a row of `(text, bold)` with the bundled fonts, and returns the column, width, and text of each run.
fn text_runs(platform: gpui_wgpu::CosmicTextSystem, cells: &[(&str, bool)]) -> Vec<(usize, f32, String)> {
    let platform = Arc::new(platform);
    TextSystem::new(platform.clone()).add_fonts(crate::settings::bundled_fonts()).unwrap();
    let mut cx = HeadlessAppContext::with_platform(platform, Arc::new(()), gpui_platform::current_headless_renderer);
    let view = |_: &mut Window, cx: &mut App| cx.new(|_| gpui::Empty);
    let window = cx.open_window(size(px(PANE.0), px(PANE.1)), view).unwrap();
    let row: Vec<vt::Cell> = cells
        .iter()
        .flat_map(|&(text, bold)| {
            let wide = ["中", "直", "한"].contains(&text);
            let cell = vt::Cell { text: text.into(), bold, wide, ..Default::default() };
            std::iter::once(cell).chain(wide.then(vt::Cell::default))
        })
        .collect();
    cx.update_window(window.into(), |_, window, _| {
        let cell = cell_size(window);
        row_ops(&row, cell, None, window)
            .into_iter()
            .filter_map(|op| match op {
                RowOp::Text { x, line } => Some((x, line.width() / cell.width, line.text.to_string())),
                _ => None,
            })
            .collect()
    })
    .unwrap()
}

/// Returns the weight that a terminal asks for to draw `text`.
fn weight_of(text: &str, bold: bool) -> f32 {
    let platform = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(crate::settings::DEFAULT_FONT));
    let system = Arc::new(TextSystem::new(platform));
    system.add_fonts(crate::settings::bundled_fonts()).unwrap();
    let cell = vt::Cell { text: text.into(), bold, ..Default::default() };
    font_of_cell(&cell, &WindowTextSystem::new(system)).weight.0
}

#[test]
fn bold_text_that_the_font_lacks_is_drawn_at_the_weight_of_bold_fallback_fonts() {
    for text in ["✔", "☑", "★", "中", "直", "한", "ع"] {
        assert_eq!(weight_of(text, true), 700.0, "bold {text}");
        assert_eq!(weight_of(text, false), 400.0, "regular {text}");
    }
    for text in ["a", "✓", "→", "⌘", "⚠", "✗", "●", "❯", "⚡", "\u{e0a0}"] {
        assert_eq!(weight_of(text, true), 600.0, "bold {text}");
    }
}

#[test]
fn text_that_the_font_lacks_is_drawn_at_400_when_regular_text_has_another_weight() {
    // Setup
    let mut settings = (*crate::settings::get()).clone();
    settings.font_weight = 500;
    crate::settings::set(settings);

    // Execute
    let weights = ["✔", "中", "a", "✓"].map(|text| weight_of(text, false));
    let runs = text_runs(
        gpui_wgpu::CosmicTextSystem::new_without_system_fonts(crate::settings::DEFAULT_FONT),
        &[("a", false), ("✔", false), ("b", false)],
    );

    // Assert
    assert_eq!(weights, [400.0, 400.0, 500.0, 500.0]);
    assert_eq!(runs.len(), 3, "{runs:?}");
}

#[test]
fn bold_text_that_the_font_lacks_keeps_the_columns_of_the_text_around_it() {
    // Setup
    let without_system_fonts = || gpui_wgpu::CosmicTextSystem::new_without_system_fonts(crate::settings::DEFAULT_FONT);

    // Execute
    let between_regular =
        text_runs(without_system_fonts(), &[("a", false), ("✔", true), ("b", false), ("中", true), ("c", false)]);
    let between_bold =
        text_runs(without_system_fonts(), &[("o", true), ("k", true), ("✔", true), ("o", true), ("k", true)]);

    // Assert
    let run = |x, width, text: &str| (x, width, text.to_owned());
    let expected = [run(0, 1.0, "a"), run(1, 1.0, "✔"), run(2, 1.0, "b"), run(3, 2.0, "中"), run(5, 1.0, "c")];
    assert_eq!(between_regular, expected);
    assert_eq!(between_bold, [run(0, 2.0, "ok"), run(2, 1.0, "✔"), run(3, 2.0, "ok")]);
}

#[test]
fn a_saved_shot_is_a_png_of_what_the_window_shows_and_leaves_no_other_file() {
    // Setup
    let folder = std::env::temp_dir().join(format!("egregore-ui-shot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("shot.png");
    let platform = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(crate::settings::DEFAULT_FONT));
    let mut cx = HeadlessAppContext::with_platform(platform, Arc::new(()), gpui_platform::current_headless_renderer);
    let pane = Bounds::new(point(px(0.0), px(0.0)), size(px(60.0), px(40.0)));
    let content = Bounds::new(pane.origin, size(px(30.0), px(40.0)));
    let window = cx.open_window(pane.size, |_, cx| cx.new(|_| Hatched { pane, content })).unwrap();
    let shown = cx
        .update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
            window.render_to_image().unwrap()
        })
        .unwrap();

    // Execute
    crate::control::save_shot(window.into(), &mut cx, &path).unwrap();

    // Assert
    assert_eq!(image::open(&path).unwrap().into_rgba8(), shown);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    std::fs::remove_dir_all(folder).unwrap();
}
