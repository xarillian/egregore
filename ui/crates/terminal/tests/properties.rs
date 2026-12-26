mod support;

use proptest::prelude::*;
use terminal::{Cell, Vt};

use support::theme;

/// Output with the escape sequences that move the cursor, edit lines, and switch screens.
fn output() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        4 => "[a-z ]{1,12}",
        2 => prop::sample::select(vec!["日本", "✍️", "👩‍👩‍👧", "👍🏽", "🇨🇦", "e\u{301}", "\u{200d}", "\u{fe0f}"]).prop_map(str::to_owned),
        2 => prop::sample::select(vec!["\r\n", "\n", "\r", "\t", "\x08", "\x1b[K", "\x1b[J", "\x1b[2J", "\x1b[3J", "\x1bM", "\x1b[?1049h", "\x1b[?1049l", "\x1b7", "\x1b8", "\x1bc", "\x1b[?7l", "\x1b[?7h", "\x1b[4h", "\x1b[4l"]).prop_map(str::to_owned),
        2 => (0u8..12, prop::sample::select(vec!['A', 'B', 'C', 'D', 'G', 'L', 'M', 'P', 'S', 'T', 'X', '@', 'b', 'd', 'm'])).prop_map(|(n, last)| format!("\x1b[{n}{last}")),
        1 => (1u8..8, 1u8..8).prop_map(|(top, bottom)| format!("\x1b[{top};{bottom}r")),
        1 => (1u8..8, 1u8..24).prop_map(|(row, column)| format!("\x1b[{row};{column}H")),
    ];
    prop::collection::vec(piece, 0..40).prop_map(|pieces| pieces.concat())
}

fn screen(vt: &mut Vt) -> Vec<Vec<Cell>> {
    vt.frame().rows.iter().map(|row| row.to_vec()).collect()
}

proptest! {
    #[test]
    fn output_makes_the_same_screen_wherever_a_read_splits_it(output in output(), at in any::<prop::sample::Index>()) {
        let (mut whole, mut split) = (Vt::new(20, 6, &theme()), Vt::new(20, 6, &theme()));
        let (first, second) = output.as_bytes().split_at(at.index(output.len() + 1));

        whole.write(output.as_bytes());
        split.write(first);
        split.frame();
        split.write(second);

        prop_assert!(screen(&mut whole) == screen(&mut split));
        prop_assert_eq!(whole.cursor_position(), split.cursor_position());
    }

    #[test]
    fn a_wide_cell_is_followed_by_an_empty_one(output in output(), columns in 2u16..24) {
        let mut vt = Vt::new(columns, 6, &theme());

        vt.write(output.as_bytes());

        for row in screen(&mut vt) {
            for (x, cell) in row.iter().enumerate().filter(|(_, cell)| cell.wide) {
                prop_assert!(row.get(x + 1).is_some_and(|tail| tail.text.is_empty()), "{:?} at {x}", cell.text);
            }
        }
    }

    #[test]
    fn a_resize_keeps_the_cursor_and_every_row_on_the_grid(output in output(), sizes in prop::collection::vec((1u16..40, 1u16..12), 1..5)) {
        let mut vt = Vt::new(20, 6, &theme());
        vt.write(output.as_bytes());

        for (columns, rows) in sizes {
            vt.resize(columns, rows, 8, 16);
            let frame = vt.frame();

            prop_assert_eq!(frame.rows.len(), usize::from(rows));
            prop_assert!(frame.rows.iter().all(|row| row.len() == usize::from(columns.max(2))));
            let total = vt.scrollbar().total;
            prop_assert!(u64::from(vt.cursor_position().row) < total);
            vt.write(b"still writes");
        }
    }

    #[test]
    fn a_search_finds_what_the_screen_shows(before in output(), word in "[a-z]{3,8}") {
        let mut vt = Vt::new(20, 6, &theme());
        vt.write(before.as_bytes());
        vt.write(format!("\x1bc{word}").as_bytes());

        vt.start_search(&word.to_uppercase());

        prop_assert_eq!(vt.search_progress().total, 1);
        prop_assert_eq!(vt.search_spans().len(), 1);
    }
}
