mod support;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use proptest::prelude::*;
use proptest::sample::{Index, select};
use terminal::{
    Cell, CellPosition, Key, KeyPress, Mods, MouseAction, MouseButton, MouseEvent, Rgb, SearchStep, Vt, contrast,
    readable,
};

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

/// Bytes that no program should write: noise, and sequences with any numbers and any last byte.
fn noise() -> impl Strategy<Value = Vec<u8>> {
    let number = prop_oneof![0u32..12, any::<u32>()];
    let sequence = (
        select(vec!["\x1b[", "\x1b[?", "\x1b[>", "\x1b[=", "\x1b]", "\x1bP"]),
        prop::collection::vec(number, 0..4),
        0x20u8..0x7f,
    )
        .prop_map(|(start, numbers, last)| {
            let numbers: Vec<String> = numbers.iter().map(u32::to_string).collect();
            [start.as_bytes(), numbers.join(";").as_bytes(), &[last]].concat()
        });
    let piece = prop_oneof![
        3 => sequence,
        1 => prop::collection::vec(any::<u8>(), 0..8),
        2 => output().prop_map(String::into_bytes),
    ];
    prop::collection::vec(piece, 0..12).prop_map(|pieces| pieces.concat())
}

/// A terminal of 20 columns and 6 rows, and as many lines in it as `lines` has.
fn terminal_with(lines: &[String]) -> Vt {
    let mut vt = Vt::new(20, 6, &theme());
    vt.write(lines.join("\r\n").as_bytes());
    vt
}

fn lines(most: usize) -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec("([a-z]|日| ){0,50}", 1..most)
}

/// The lines as the program wrote them: rows that the terminal wrapped are joined.
fn written_lines(vt: &Vt) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut start = 0;
    loop {
        let read = vt.text_rows(start, 128);
        for row in &read.rows {
            let line = lines.last_mut().unwrap();
            row.cells.iter().for_each(|cell| line.push_str(if cell.text.is_empty() { " " } else { &cell.text }));
            if !row.wrapped {
                lines.push(String::new());
            }
        }
        start += read.rows.len() as u64;
        if start >= read.total {
            return without_blanks(&lines);
        }
    }
}

fn without_blanks(lines: &[String]) -> Vec<String> {
    let mut lines: Vec<String> = lines.iter().map(|line| line.trim_end().to_owned()).collect();
    lines.truncate(lines.iter().rposition(|line| !line.is_empty()).map_or(0, |last| last + 1));
    lines
}

proptest! {
    #[test]
    fn no_output_breaks_the_screen(noise in noise(), columns in 1u16..24, rows in 1u16..8) {
        // Setup
        let mut vt = Vt::new(columns, rows, &theme());

        // Execute
        vt.write(&noise);

        // Assert
        let frame = vt.frame();
        prop_assert_eq!(frame.rows.len(), usize::from(rows));
        prop_assert!(frame.rows.iter().all(|row| row.len() == usize::from(columns.max(2))));
        let bar = vt.scrollbar();
        prop_assert!(bar.offset + bar.len <= bar.total, "{bar:?}");
        prop_assert!(u64::from(vt.cursor_position().row) < bar.total);
    }

    #[test]
    fn a_line_reads_the_same_after_any_resize(lines in lines(12), sizes in prop::collection::vec((2u16..60, 1u16..12), 1..5)) {
        // Setup
        let mut vt = terminal_with(&lines);

        for (columns, rows) in sizes {
            // Execute
            vt.resize(columns, rows, 8, 16);

            // Assert
            prop_assert_eq!(written_lines(&vt), without_blanks(&lines), "at {}×{}", columns, rows);
        }
    }

    #[test]
    fn the_cursor_stays_after_the_last_character_when_the_terminal_narrows(
        text in "([a-z]|日){1,60}",
        (columns, rows) in (2u16..20, 1u16..8),
    ) {
        // Setup
        let mut vt = Vt::new(20, 6, &theme());
        vt.write(text.as_bytes());

        // Execute
        vt.resize(columns, rows, 8, 16);
        vt.write("é".as_bytes());

        // Assert
        prop_assert_eq!(written_lines(&vt), [format!("{text}é")]);
    }

    #[test]
    fn scrolling_stops_at_both_ends_of_the_history(
        lines in lines(40),
        moves in prop::collection::vec(prop_oneof![-20isize..20, any::<isize>()], 0..6),
        row in 0usize..80,
    ) {
        // Setup
        let mut vt = terminal_with(&lines);

        // Execute
        let mut scrolled = vt.scrollbar();
        let last = i128::from(scrolled.total - scrolled.len);
        for delta in moves {
            let expected = (i128::from(scrolled.offset) + delta as i128).clamp(0, last);
            vt.scroll_viewport(delta);
            scrolled = vt.scrollbar();

            // Assert
            prop_assert_eq!(i128::from(scrolled.offset), expected, "after {}", delta);
        }
        vt.scroll_to_row(row);
        prop_assert_eq!(i128::from(vt.scrollbar().offset), (row as i128).min(last));
    }

    #[test]
    fn a_selection_reads_the_same_in_either_direction_and_after_more_output(
        lines in lines(20),
        (a, b) in any::<((Index, u16), (Index, u16))>(),
        more in lines(20),
    ) {
        // Setup
        let mut vt = terminal_with(&lines);
        let written = vt.cursor_position().row as usize + 1;
        let [a, b] = [a, b].map(|(row, column)| CellPosition { row: row.index(written) as u32, col: column % 20 });

        // Execute
        vt.select_at(Some(a), Some(b), "cell").unwrap();
        let forward = vt.selection_text();
        vt.select_at(Some(b), Some(a), "cell").unwrap();
        let backward = vt.selection_text();
        vt.write(format!("\r\n{}", more.join("\r\n")).as_bytes());

        // Assert
        prop_assert_eq!(&forward, &backward);
        prop_assert_eq!(vt.selection_text(), forward);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn a_search_counts_every_match_in_a_long_history_and_steps_through_them_in_a_circle(
        before in prop::collection::vec(any::<bool>(), 1..200),
        during in prop::collection::vec(any::<bool>(), 0..200),
    ) {
        // Setup
        let text = |lines: &[bool]| {
            let lines: String = lines.iter().map(|matches| if *matches { "a Needle here\r\n" } else { "hay\r\n" }).collect();
            lines.repeat(12)
        };
        let mut vt = Vt::new(20, 6, &theme());
        vt.write(text(&before).as_bytes());
        let expected = 12 * before.iter().chain(&during).filter(|matches| **matches).count();

        // Execute
        vt.start_search("needle");
        vt.write(text(&during).as_bytes());
        while !vt.search_progress().complete {
            vt.progress_search();
        }

        // Assert
        prop_assert_eq!(vt.search_progress().total, expected);
        for step in 0..=expected.min(50) {
            prop_assert_eq!(vt.search_navigate(SearchStep::Next), expected > 0);
            prop_assert_eq!(vt.search_progress().selected, (expected > 0).then(|| step % expected));
            prop_assert_eq!(vt.search_spans().iter().filter(|span| span.selected).count(), usize::from(expected > 0));
        }
    }
}

fn key() -> impl Strategy<Value = Key> {
    let named = vec![
        Key::Enter,
        Key::Tab,
        Key::Escape,
        Key::Backspace,
        Key::Insert,
        Key::Delete,
        Key::Home,
        Key::End,
        Key::PageUp,
        Key::PageDown,
        Key::Up,
        Key::Down,
        Key::Left,
        Key::Right,
    ];
    prop_oneof![select(named), (1u8..=12).prop_map(Key::Function), prop::char::range(' ', '~').prop_map(Key::Char)]
}

fn mods() -> impl Strategy<Value = Mods> {
    (0u8..16).prop_map(Mods::from_bits_truncate)
}

proptest! {
    #[test]
    fn a_program_that_asks_for_every_key_can_tell_them_all_apart(first in (key(), mods()), second in (key(), mods())) {
        // Setup
        prop_assume!(first != second);
        let mut vt = Vt::new(20, 6, &theme());
        vt.write(b"\x1b[=31u");

        // Execute
        let [a, b] = [first, second].map(|(key, mods)| vt.encode_key(&KeyPress::new(key, mods)));

        // Assert
        prop_assert!(!a.is_empty() && !b.is_empty());
        prop_assert_ne!(a, b);
    }

    #[test]
    fn a_click_reports_the_cell_under_the_pointer(
        (column, row) in (0u16..80, 0u16..30),
        (across, down) in (0.05f32..0.95, 0.05f32..0.95),
        cell in (4.0f32..40.0, 8.0f32..80.0),
    ) {
        // Setup
        let mut vt = Vt::new(80, 30, &theme());
        vt.write(b"\x1b[?1000h\x1b[?1006h");
        let click = MouseEvent {
            action: MouseAction::Press,
            button: Some(MouseButton::Left),
            mods: Mods::empty(),
            x: (f32::from(column) + across) * cell.0,
            y: (f32::from(row) + down) * cell.1,
            button_held: false,
        };

        // Execute
        let report = vt.encode_mouse(click, cell);

        // Assert
        prop_assert_eq!(String::from_utf8(report).unwrap(), format!("\x1b[<0;{};{}M", column + 1, row + 1));
    }

    #[test]
    fn pasted_text_never_ends_the_paste_itself(
        pieces in prop::collection::vec(select(vec!["\x1b[201~", "\x1b[20", "1~", "\x1b", "[201~", "rm -rf\n", "日"]), 0..12),
    ) {
        // Setup
        let mut vt = Vt::new(20, 6, &theme());
        vt.write(b"\x1b[?2004h");

        // Execute
        let sent = String::from_utf8(vt.paste_bytes(&pieces.concat())).unwrap();

        // Assert
        let pasted = sent.strip_prefix("\x1b[200~").and_then(|sent| sent.strip_suffix("\x1b[201~"));
        prop_assert!(pasted.is_some_and(|text| !text.contains("\x1b[201~")), "{sent:?}");
    }

    #[test]
    fn a_program_copies_any_text_unchanged(text in any::<String>()) {
        // Setup
        let mut vt = Vt::new(20, 6, &theme());

        // Execute
        vt.write(format!("\x1b]52;c;{}\x07", STANDARD.encode(&text)).as_bytes());

        // Assert
        prop_assert_eq!(vt.take_clipboard(), [Some(text), None]);
    }

    #[test]
    fn a_marked_link_opens_from_every_cell_of_its_text_and_from_no_other(
        before in "[a-z ]{0,30}",
        text in "[a-z]{1,40}",
        after in "[a-z ]{0,30}",
        address in "https://[a-z]{1,12}[.]ca/[a-z0-9/]{0,12}",
    ) {
        // Setup
        let mut vt = Vt::new(20, 6, &theme());
        vt.write(format!("{before}\x1b]8;;{address}\x1b\\{text}\x1b]8;;\x1b\\{after}").as_bytes());
        let marked = before.len()..before.len() + text.len();

        for cell in 0..(before.len() + text.len() + after.len()) {
            let (column, row) = ((cell % 20) as u16, (cell / 20) as u16);

            // Execute
            let hit = vt.link_at(column, row, |_, _, _| None);

            // Assert
            prop_assert_eq!(hit.as_ref().map(|hit| hit.target.as_str()), marked.contains(&cell).then_some(address.as_str()));
            let covers = |hit: terminal::LinkHit| hit.spans.iter().any(|(y, from, to)| *y == row && (*from..=*to).contains(&column));
            prop_assert!(hit.is_none_or(covers), "the link's cells leave out column {column} of row {row}");
        }
    }

    #[test]
    fn changing_a_color_for_contrast_never_leaves_less_of_it(
        (fg, bg) in any::<([u8; 3], [u8; 3])>(),
        minimum in 1.0f32..21.0,
    ) {
        // Setup
        let [fg, bg] = [fg, bg].map(|[r, g, b]| Rgb(r, g, b));

        // Execute
        let shown = readable(fg, bg, minimum);

        // Assert
        prop_assert!(contrast(shown, bg) >= contrast(fg, bg), "{shown:?} on {bg:?} reads worse than {fg:?}");
        prop_assert!(shown == fg || contrast(fg, bg) < minimum, "{fg:?} had enough contrast");
    }
}
