use super::{
    BidiRow, bidi_row, bidi_shift_x, bidi_visual_runs, is_box_drawing, scroll_steps, scrollbar_row_at, scrollbar_thumb,
    shown_title,
};
use crate::vt::Cell;
use gpui::TouchPhase;
use proptest::prelude::*;
use proptest::sample::{Index, select};

/// A row with Hebrew, Arabic, Latin, digits, brackets, table lines and wide characters.
fn row() -> impl Strategy<Value = Vec<Cell>> {
    let cell = |text: &str, wide| Cell { text: text.into(), wide, ..Default::default() };
    let right_to_left = select(vec!["א", "ב", "ם", "ع", "ل", "שׁ"]);
    let other = select(vec!["a", "Z", "1", "7", "(", ")", "[", " ", "", ".", "│", "─", "\u{202e}"]);
    let cells = prop_oneof![
        4 => right_to_left.prop_map(move |text| vec![cell(text, false)]),
        4 => other.prop_map(move |text| vec![cell(text, false)]),
        1 => Just(vec![cell("日", true), cell("", false)]),
    ];
    prop::collection::vec(cells, 1..24).prop_map(|cells| cells.concat())
}

proptest! {
    #[test]
    fn right_to_left_text_moves_every_cell_to_one_place_and_never_a_table_line(row in row()) {
        // Execute
        let Some(BidiRow { cells, map, rtl }) = bidi_row(&row) else { return Ok(()) };

        // Assert
        let mut places = map.clone();
        places.sort_unstable();
        prop_assert_eq!(places, (0..row.len()).collect::<Vec<_>>());
        prop_assert_eq!((cells.len(), rtl.len()), (row.len(), row.len()));
        for (column, &logical) in map.iter().enumerate() {
            prop_assert_eq!(cells[column].wide, row[logical].wide);
            if is_box_drawing(&row[logical]) {
                prop_assert_eq!(column, logical);
            }
            if row[logical].wide {
                prop_assert_eq!(map.get(column + 1), Some(&(logical + 1)), "the tail left its wide cell");
            }
        }
    }

    #[test]
    fn a_pointer_over_a_cell_lands_on_the_text_drawn_there(
        row in row(),
        column in any::<Index>(),
        inside in 0.05f32..0.95,
        cell_width in 5.0f32..30.0,
        mirrored in any::<bool>(),
    ) {
        // Setup
        let column = column.index(row.len());
        let drawn = bidi_row(&row).map_or(column, |visual| visual.map[column]);

        // Execute
        let x = bidi_shift_x(&row, (column as f32 + inside) * cell_width, cell_width, mirrored);

        // Assert
        prop_assert_eq!((x / cell_width) as usize, drawn);
    }

    #[test]
    fn a_selection_is_drawn_over_exactly_the_cells_it_covers(row in row(), (a, b) in any::<(Index, Index)>()) {
        // Setup
        let map = bidi_row(&row).map_or_else(|| (0..row.len()).collect(), |visual| visual.map);
        let (a, b) = (a.index(row.len()), b.index(row.len()));
        let selected = a.min(b)..=a.max(b);

        // Execute
        let runs = bidi_visual_runs(&map, *selected.start(), *selected.end());

        // Assert
        for (column, logical) in map.iter().enumerate() {
            let times = runs.iter().filter(|(from, to)| (*from..=*to).contains(&column)).count();
            prop_assert_eq!(times, usize::from(selected.contains(logical)), "column {}", column);
        }
    }
}

proptest! {
    #[test]
    fn small_touchpad_moves_add_up_to_the_distance_scrolled(
        moves in prop::collection::vec(-3.0f32..3.0, 0..60),
        rows in 4u8..100,
    ) {
        // Setup
        let mut scrolled = 0.7;
        scroll_steps(&mut scrolled, TouchPhase::Started, 0.0, f32::from(rows));
        let distance: f32 = moves.iter().sum();

        // Execute
        let steps: i32 =
            moves.iter().map(|lines| scroll_steps(&mut scrolled, TouchPhase::Moved, *lines, f32::from(rows))).sum();

        // Assert
        prop_assert!((steps as f32 - distance).abs() < 1.001, "{distance} lines took {steps} steps");
    }

    #[test]
    fn a_scrollbar_thumb_stays_in_its_track_and_dragging_it_in_place_scrolls_nowhere(
        len in 1u64..200,
        hidden in 1u64..20_000,
        offset in any::<Index>(),
        track in 60.0f32..2000.0,
    ) {
        // Setup
        let (total, min) = (len + hidden, 20.0);
        let offset = offset.index(hidden as usize + 1);

        // Execute
        let (top, thumb) = scrollbar_thumb(total, offset as u64, len, track, min).unwrap();
        let row = scrollbar_row_at(total, len, track, min, top);

        // Assert
        prop_assert!(top >= 0.0 && thumb >= min && top + thumb <= track + 0.01, "{top} + {thumb} in {track}");
        prop_assert_eq!(row, offset);
    }

    #[test]
    fn a_title_reads_the_same_in_every_frame_of_its_agents_spinner(
        title in "[a-zA-Z][a-zA-Z0-9 ]{0,20}",
        prefix in "[a-zπ]{1,3}",
        frame in select(vec!['⠋', '⠹', '⣾', '·', '✢', '✳', '✶', '✻', '✽', '◐', '◓']),
        braille in prop::char::range('\u{2801}', '\u{28ff}'),
    ) {
        // Execute
        let (leading, after_prefix) = (format!("{frame} {title}"), format!("{prefix} {braille} {title}"));

        // Assert
        prop_assert_eq!(shown_title(&leading), title.as_str());
        prop_assert_eq!(shown_title(&after_prefix), format!("{prefix} {title}"));
    }
}
