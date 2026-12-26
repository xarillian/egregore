mod support;

use std::rc::Rc;

use terminal::{Rgb, Theme, Underline, Vt, is_graphic, readable};

use support::theme;

#[test]
fn synchronized_output_captures_alternate_screen_after_entering() {
    let mut vt = Vt::new(20, 3, &theme());
    assert!(!vt.frame().alt_screen);

    vt.write(b"\x1b[?1049h\x1b[41m\x1b[2J\x1b[?2026h");
    let frame = vt.frame();
    assert!(frame.alt_screen);
    assert_eq!(frame.rows[0][0].bg, Some(theme().palette16[1]));
    assert!(vt.render_hold_deadline().is_some());

    vt.write(b"\x1b[?1049l");
    assert!(!vt.alt_screen());
    assert!(vt.frame().alt_screen);
    vt.write(b"\x1b[?2026l");
    assert!(!vt.frame().alt_screen);
}

#[test]
fn synchronized_output_captures_primary_screen_after_leaving() {
    let mut vt = Vt::new(20, 3, &theme());
    vt.write(b"shell\x1b[?1049h");
    assert!(vt.frame().alt_screen);

    vt.write(b"\x1b[?1049l\x1b[?2026h");
    let frame = vt.frame();
    assert!(!frame.alt_screen);
    assert_eq!(frame.rows[0][0].text, "s");
    assert!(vt.render_hold_deadline().is_some());

    vt.write(b"\x1b[?1049h");
    assert!(vt.alt_screen());
    assert!(!vt.frame().alt_screen);
    vt.write(b"\x1b[?2026l");
    assert!(vt.frame().alt_screen);
}

#[test]
fn styled_text_reaches_the_frame() {
    let mut vt = Vt::new(20, 3, &theme());
    vt.write(b"hi \x1b[1;31mred\x1b[0m\r\n\xe4\xb8\xad!");
    let f = vt.frame();
    assert_eq!(f.rows.len(), 3);
    let first: String = f.rows[0].iter().map(|c| c.text.as_str()).collect();
    assert!(first.starts_with("hi red"), "{first:?}");
    assert!(f.rows[0][3].bold);
    assert_eq!(f.rows[0][3].fg, theme().palette16[1]);
    assert!(f.rows[1][0].wide);
    assert_eq!(f.rows[1][0].text, "中");
    assert_eq!(f.rows[1][1].text, "");
    assert_eq!(f.rows[1][2].text, "!");
    let c = f.cursor.unwrap();
    assert_eq!((c.x, c.y), (3, 1));
}

#[test]
fn a_frame_reads_again_only_the_rows_that_changed() {
    let mut vt = Vt::new(20, 4, &theme());
    // The cursor ends on the last row: the row it leaves counts as changed.
    vt.write(b"one\r\ntwo\r\nthree\r\n");
    let before = vt.frame();
    vt.write(b"\x1b[2;1Hchanged");
    let after = vt.frame();
    let same = |y: usize| Rc::ptr_eq(&before.rows[y], &after.rows[y]);
    assert!(same(0) && same(2), "untouched rows aren't read again");
    assert!(!same(1));
    assert!(after.rows[1].iter().map(|c| c.text.as_str()).collect::<String>().starts_with("changed"));
    vt.write(b"\x1b]4;1;rgb:12/34/56\x1b\\");
    let recolored = vt.frame();
    assert!(!Rc::ptr_eq(&after.rows[0], &recolored.rows[0]), "a palette change reads every row");
}

#[test]
fn text_that_would_vanish_turns_readable() {
    let (ink, white, dark_red) = (Rgb(0x25, 0x27, 0x2c), Rgb(0xff, 0xff, 0xff), Rgb(0x46, 0x1e, 0x20));
    assert_eq!(readable(ink, white, 1.6), ink);
    assert_ne!(readable(ink, dark_red, 1.6), ink);
    assert_eq!(readable(Rgb(0xfa, 0xfa, 0xfa), white, 1.6), Rgb(0x1b, 0x1b, 0x1e));
    // Dim text keeps its color.
    assert_eq!(readable(Rgb(0x7b, 0x7e, 0x87), white, 1.6), Rgb(0x7b, 0x7e, 0x87));
}

#[test]
fn program_colors_are_unchanged_by_default_and_contrast_reloads_live() {
    let mut vt = Vt::new(8, 4, &theme());
    let original = theme();
    assert_eq!(original.minimum_contrast, 1.0);
    vt.write(b"\x1b[38;2;215;153;33;48;2;104;157;106m XX  \x1b[0m\r\n\x1b[38;5;178;48;5;72m XX  \x1b[0m\r\n\x1b[33;46m XX  \x1b[0m");
    let expected = [Rgb(215, 153, 33), Rgb(215, 175, 0), original.palette16[3]];
    let before = vt.frame();
    for (row, fg) in before.rows.iter().zip(expected) {
        assert_eq!(row[1].fg, fg);
    }
    vt.set_theme(Theme { minimum_contrast: 1.6, ..original.clone() });
    let adjusted = vt.frame();
    for (i, fg) in expected.iter().enumerate() {
        assert_ne!(adjusted.rows[i][1].fg, *fg);
        assert!(!Rc::ptr_eq(&before.rows[i], &adjusted.rows[i]));
    }
    vt.set_theme(original);
    let restored = vt.frame();
    for (i, fg) in expected.iter().enumerate() {
        assert_eq!(restored.rows[i][1].fg, *fg);
    }
}

#[test]
fn graphics_keep_low_contrast_colors_in_frames() {
    let mut vt = Vt::new(8, 2, &theme());
    vt.set_theme(Theme { minimum_contrast: 1.6, ..theme() });
    let fg = Rgb(30, 31, 40);
    for code in
        (0x2500..=0x259f).chain(0xe0b0..=0xe0d7).chain(0x1fb00..=0x1fbff).chain(0x1cc00..=0x1cebf).chain([0x23fa])
    {
        let ch = char::from_u32(code).unwrap();
        vt.write(format!("\x1b[H\x1b[38;2;30;31;40;48;2;32;33;42m{ch}X").as_bytes());
        let frame = vt.frame();
        assert_eq!(frame.rows[0][0].fg, fg, "{code:x}");
        let text = frame.rows[0].iter().find(|c| c.text == "X").unwrap();
        assert_ne!(text.fg, fg, "ordinary text still gets contrast adjustment");
    }
    for code in [0x24ff, 0x25a0, 0xe0af, 0xe0d8, 0x1faff, 0x1fc00, 0x1cbff, 0x1cec0] {
        assert!(!is_graphic(&char::from_u32(code).unwrap().to_string()), "{code:x}");
    }
}

#[test]
fn cells_carry_the_underline_style_and_its_color() {
    let mut vt = Vt::new(20, 6, &theme());
    // Every way to ask for each style, one cell each.
    let styles = [
        ("4", Some(Underline::Single)),
        ("4:1", Some(Underline::Single)),
        ("21", Some(Underline::Double)),
        ("4:2", Some(Underline::Double)),
        ("4:3", Some(Underline::Curly)),
        ("4:4", Some(Underline::Dotted)),
        ("4:5", Some(Underline::Dashed)),
        ("4:0", None),
    ];
    for (sgr, _) in styles {
        vt.write(format!("\x1b[{sgr}mx\x1b[0m").as_bytes());
    }
    let frame = vt.frame();
    for (x, (sgr, style)) in styles.into_iter().enumerate() {
        assert_eq!(frame.rows[0][x].underline, style, "SGR {sgr}");
        assert_eq!(frame.rows[0][x].underline_color, None, "SGR {sgr}");
    }
    assert_eq!(frame.rows[0][styles.len()].underline, None);

    // The color in both spellings, from the palette, taken back with 59,
    // and without an underline to draw it.
    vt.write(b"\r\n\x1b[38;2;1;2;3m");
    vt.write(b"\x1b[4:3m\x1b[58:2::255:0:0ma\x1b[58;2;0;255;0mb\x1b[58:5:196mc\x1b[58;5;1md\x1b[59me\x1b[24m\x1b[58:2::255:0:0mf\x1b[0m");
    let frame = vt.frame();
    let colors: Vec<_> = frame.rows[1][..6].iter().map(|c| c.underline_color).collect();
    assert_eq!(
        colors,
        [Some(Rgb(255, 0, 0)), Some(Rgb(0, 255, 0)), Some(Rgb(255, 0, 0)), Some(theme().palette16[1]), None, None]
    );
    assert!(frame.rows[1][..5].iter().all(|c| c.underline == Some(Underline::Curly) && c.fg == Rgb(1, 2, 3)));
    assert_eq!(frame.rows[1][5].underline, None);

    // Reverse video swaps the text's colors, not the underline's.
    vt.write(b"\r\n\x1b[7;4;58:2::9:8:7mr\x1b[0m");
    let c = vt.frame().rows[2][0].clone();
    assert_eq!((c.underline, c.underline_color), (Some(Underline::Single), Some(Rgb(9, 8, 7))));
}

#[test]
fn underline_color_set_before_the_underline_appears_with_it() {
    let mut vt = Vt::new(20, 2, &theme());
    // 58 first, no underline yet: the color waits on the style, not the order.
    vt.write(b"\x1b[58:5:196ma\x1b[4:2mb\x1b[24mc\x1b[4md\x1b[58:2::1:2:3me\x1b[0m");
    let frame = vt.frame();
    let cells: Vec<_> = frame.rows[0][..5].iter().map(|c| (c.underline, c.underline_color)).collect();
    let (red, own) = (Some(Rgb(255, 0, 0)), Some(Rgb(1, 2, 3)));
    assert_eq!(
        cells,
        [
            (None, None),
            (Some(Underline::Double), red),
            (None, None),
            (Some(Underline::Single), red),
            (Some(Underline::Single), own)
        ]
    );
}

#[test]
fn a_resize_shows_the_screen_that_an_update_holds_back() {
    let mut vt = Vt::new(20, 3, &theme());
    vt.write(b"before\x1b[?2026h\r\x1b[Kafter");

    vt.resize(10, 2, 8, 16);

    let frame = vt.frame();
    assert_eq!(frame.rows.iter().map(|row| row.len()).collect::<Vec<_>>(), [10, 10]);
    assert_eq!(frame.rows[0][0].text, "a");
    assert_eq!(vt.render_hold_deadline(), None);
}
