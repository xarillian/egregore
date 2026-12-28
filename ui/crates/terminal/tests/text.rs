mod support;

use terminal::{Cell, TextRow, Vt};

use support::theme;

#[test]
fn viewport_row_matches_rendered_graphemes() {
    let mut vt = Vt::new(12, 2, &theme());
    let long = format!("ב{}", "\u{301}".repeat(18));
    vt.write(format!("A\x1b[8mא\x1b[0m{long}界").as_bytes());
    let frame = vt.frame();
    let viewport = vt.viewport_row(0).unwrap();

    assert_eq!(frame.rows[0][2].text, long);
    let columns = |row: &[Cell]| row.iter().map(|c| (c.text.clone(), c.wide)).collect::<Vec<_>>();
    assert_eq!(columns(&frame.rows[0]), columns(&viewport));
}

#[test]
fn terminal_rows_read_history_graphemes_and_wrap_without_spacer_cells() {
    let mut vt = Vt::new(5, 2, &theme());
    vt.write("a\u{301}xyz界!\r\nlast".as_bytes());
    let text = vt.text_rows(0, 2);
    assert_eq!(text.total, 3);
    let [head, tail] = text.rows.as_slice() else { panic!("expected two rows") };
    assert!(head.wrapped);
    assert!(!tail.wrapped);
    let cells = |row: &TextRow| row.cells.iter().map(|c| (c.text.clone(), c.wide)).collect::<Vec<_>>();
    assert_eq!(
        cells(head),
        [("a\u{301}".into(), false), ("x".into(), false), ("y".into(), false), ("z".into(), false)]
    );
    assert_eq!(cells(tail), [("界".into(), true), ("!".into(), false), ("".into(), false), ("".into(), false)]);
    assert!(vt.text_rows(3, 1).rows.is_empty());
    assert!(vt.text_rows(0, 0).rows.is_empty());

    vt.write(b"\x1b[?1049h\x1b[Halt");
    let alt = vt.text_rows(0, 1);
    assert_eq!(alt.total, 2);
    assert_eq!(alt.rows[0].cells[0].text, "a");
}

#[test]
fn terminal_rows_cap_large_reads() {
    let mut vt = Vt::new(10, 4, &theme());
    for line in 0..200 {
        vt.write(format!("{line:03}\r\n").as_bytes());
    }
    let result = vt.text_rows(20, u64::MAX);
    assert_eq!(result.total, 201);
    assert_eq!(result.rows.len(), 128);
    assert_eq!(result.rows[0].cells[1].text, "2");
}

#[test]
fn scrollback_retains_five_thousand_styled_lines() {
    for cols in [80, 200] {
        let mut vt = Vt::new(cols, 25, &theme());
        for line in 1..=5000 {
            vt.write(format!("\x1b[1;31m{line:04}\x1b[0m {}\r\n", "x".repeat(cols as usize - 6)).as_bytes());
        }
        vt.scroll_viewport(-10_000);
        for first in (1..=5000).step_by(25) {
            let frame = vt.frame();
            for (offset, row) in frame.rows.iter().enumerate() {
                let text: String = row.iter().map(|c| c.text.as_str()).collect();
                assert!(text.starts_with(&format!("{:04} ", first + offset)), "{cols} columns: {text:?}");
            }
            vt.scroll_viewport(25);
        }
    }
}

#[test]
fn scroll_to_top_reaches_the_oldest_line_and_bottom_returns() {
    let mut vt = Vt::new(20, 5, &theme());
    for line in 1..=50 {
        vt.write(format!("{line:04}\r\n").as_bytes());
    }
    let visible = |vt: &mut Vt| -> Vec<String> {
        vt.frame().rows.iter().map(|row| row.iter().map(|c| c.text.as_str()).collect::<String>()).collect()
    };
    vt.scroll_to_top();
    let top = visible(&mut vt);
    assert!(top[0].starts_with("0001"), "{top:?}");
    vt.scroll_to_bottom();
    let bottom = visible(&mut vt);
    assert!(bottom.iter().any(|row| row.starts_with("0050")), "{bottom:?}");
}

#[test]
fn vs16_makes_an_emoji_two_cells_wide() {
    let mut vt = Vt::new(10, 2, &theme());
    vt.write("\u{270d}\u{fe0f}!\x1bc\u{270d}\u{fe0f}!".as_bytes());
    let f = vt.frame();
    assert!(f.rows[0][0].wide, "also after a reset");
    assert_eq!(f.rows[0][0].text, "\u{270d}\u{fe0f}");
    assert_eq!(f.rows[0][2].text, "!");
}

#[test]
fn a_letter_after_a_character_that_two_reads_share_is_kept() {
    let accented = "e\u{301}abc".as_bytes();
    let mut vt = Vt::new(20, 1, &theme());

    vt.write(&accented[..2]);
    vt.write(&accented[2..]);

    let texts: Vec<String> = vt.viewport_row(0).unwrap().into_iter().take(4).map(|cell| cell.text).collect();
    assert_eq!(texts, ["e\u{301}", "a", "b", "c"]);
}
