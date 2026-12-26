mod support;

use terminal::{Mods, MouseAction, MouseButton, MouseEvent, Vt};

use support::theme;

fn report(
    vt: &mut Vt,
    action: MouseAction,
    button: Option<MouseButton>,
    (x, y): (f32, f32),
    cell: (f32, f32),
    button_held: bool,
) -> Vec<u8> {
    vt.encode_mouse(MouseEvent { action, button, mods: Mods::empty(), x, y, button_held }, cell)
}

#[test]
fn mouse_reports_the_cell_under_the_pointer_with_fractional_cells() {
    // Programs that take the mouse (pi, vim) get the pointer's cell. At
    // zoom 1.3 a cell is 11.7 px; rounded to 11 the column ran ahead.
    let mut vt = Vt::new(80, 2, &theme());
    vt.write(b"\x1b[?1000h\x1b[?1006h");
    let (cw, ch) = (11.7, 30.0);
    let x = 39.0 * cw + 5.0; // inside column 39 (1-based 40)
    let bytes = report(&mut vt, MouseAction::Press, Some(MouseButton::Left), (x, 10.0), (cw, ch), false);
    assert_eq!(String::from_utf8_lossy(&bytes), "\x1b[<0;40;1M");
}

#[test]
fn mouse_hover_tracks_only_changed_cells_and_respects_button_mode() {
    let mut vt = Vt::new(80, 2, &theme());
    let size = (10.0, 20.0);
    vt.write(b"\x1b[?1003h\x1b[?1006h");
    assert_eq!(report(&mut vt, MouseAction::Motion, None, (15.0, 5.0), size, false), b"\x1b[<35;2;1M");
    assert!(report(&mut vt, MouseAction::Motion, None, (16.0, 5.0), size, false).is_empty());
    assert_eq!(report(&mut vt, MouseAction::Motion, None, (25.0, 5.0), size, false), b"\x1b[<35;3;1M");
    vt.write(b"\x1b[?1002h");
    assert!(report(&mut vt, MouseAction::Motion, None, (35.0, 5.0), size, false).is_empty());
    assert_eq!(
        report(&mut vt, MouseAction::Motion, Some(MouseButton::Left), (35.0, 5.0), size, true),
        b"\x1b[<32;4;1M"
    );
    vt.write(b"\x1b[?1003h\x1b[?1016h");
    assert_eq!(report(&mut vt, MouseAction::Motion, None, (15.0, 5.0), size, false), b"\x1b[<35;15;5M");
    assert_eq!(report(&mut vt, MouseAction::Motion, None, (16.0, 5.0), size, false), b"\x1b[<35;16;5M");
}

#[test]
fn mouse_clicks_do_not_report_same_cell_drags_in_any_cell_encoding() {
    let size = (11.7, 20.0);
    for tracking in [b"\x1b[?1002h".as_slice(), b"\x1b[?1003h"] {
        for format in [b"".as_slice(), b"\x1b[?1005h", b"\x1b[?1006h", b"\x1b[?1015h"] {
            let mut vt = Vt::new(80, 2, &theme());
            vt.write(tracking);
            vt.write(format);
            let left = Some(MouseButton::Left);
            for _ in 0..2 {
                assert!(!report(&mut vt, MouseAction::Press, left, (15.0, 5.0), size, true).is_empty());
                assert!(report(&mut vt, MouseAction::Motion, left, (15.0, 5.0), size, true).is_empty());
                assert!(report(&mut vt, MouseAction::Motion, left, (16.0, 6.0), size, true).is_empty());
                assert!(!report(&mut vt, MouseAction::Release, left, (16.0, 6.0), size, false).is_empty());
                assert!(report(&mut vt, MouseAction::Motion, None, (16.0, 6.0), size, false).is_empty());
            }
            assert!(!report(&mut vt, MouseAction::Press, left, (15.0, 5.0), size, true).is_empty());
            assert!(!report(&mut vt, MouseAction::Motion, left, (25.0, 5.0), size, true).is_empty());
            assert!(report(&mut vt, MouseAction::Motion, left, (26.0, 6.0), size, true).is_empty());
            // Another button can report at the same cell; press/release are never filtered.
            let right = Some(MouseButton::Right);
            assert!(!report(&mut vt, MouseAction::Press, right, (25.0, 5.0), size, true).is_empty());
            assert!(report(&mut vt, MouseAction::Motion, right, (26.0, 6.0), size, true).is_empty());
            assert!(!report(&mut vt, MouseAction::Motion, left, (26.0, 6.0), size, true).is_empty());
            assert!(!report(&mut vt, MouseAction::Release, right, (26.0, 6.0), size, true).is_empty());
        }
    }
}

#[test]
fn button_motion_needs_the_views_press_ownership_gate() {
    let mut vt = Vt::new(80, 2, &theme());
    vt.write(b"\x1b[?1002h\x1b[?1006h");
    // Ghostty trusts the event's button even if this pane never saw a press.
    assert_eq!(
        report(&mut vt, MouseAction::Motion, Some(MouseButton::Left), (35.0, 5.0), (10.0, 20.0), false),
        b"\x1b[<32;4;1M"
    );
}
