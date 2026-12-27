//! Uses the mouse on a drawn terminal, and checks what the program gets and what the window does.

use super::{TerminalEvent, TerminalView};
use crate::hc::DATA;
use gpui::{
    ClipboardItem, Entity, Modifiers, MouseButton, Pixels, Point, ScrollDelta, ScrollEvent, TestAppContext,
    VisualTestContext, point, px, size,
};
use std::cell::RefCell;
use std::rc::Rc;

struct Program<'a> {
    view: Entity<TerminalView>,
    cx: &'a mut VisualTestContext,
    frames: Box<dyn Iterator<Item = (u32, u8, Vec<u8>)>>,
    events: Rc<RefCell<Vec<String>>>,
}

/// A terminal that fills the window and has a program behind it that wrote `output`.
fn program<'a>(cx: &'a mut TestAppContext, output: &str) -> Program<'a> {
    cx.update(gpui_base::init);
    let (view, cx) = cx.add_window_view(|_, cx| TerminalView::attach(crate::hc::offline(), "t1".into(), (40, 10), cx));
    cx.simulate_resize(size(px(400.), px(200.)));
    cx.run_until_parked();
    let (core, frames) = crate::hc::recording();
    let events = Rc::new(RefCell::new(Vec::new()));
    let seen = events.clone();
    cx.update(|_, cx| {
        cx.subscribe(&view, move |_, event, _| {
            seen.borrow_mut().push(match event {
                TerminalEvent::ContextMenu(_) => "menu".into(),
                TerminalEvent::Link(click) => format!("link {}", click.handlers.len()),
                TerminalEvent::ScrollChanged => "scrolled".into(),
                TerminalEvent::SelectionChanged => "selected".into(),
                _ => return,
            });
        })
        .detach();
    });
    view.update(cx, |view, _| {
        let mut grid = view.grid.borrow_mut();
        (grid.core, grid.channel) = (core, Some(7));
        grid.vt.write(output.as_bytes());
    });
    let mut program = Program { view, cx, frames: Box::new(frames), events };
    program.redraw();
    program.input();
    program
}

impl Program<'_> {
    fn redraw(&mut self) {
        self.view.update(self.cx, |_, cx| cx.notify());
        self.cx.run_until_parked();
        self.cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// The middle of a cell, both counted from 0.
    fn cell(&mut self, column: u16, row: u16) -> Point<Pixels> {
        self.view.read_with(self.cx, |view, _| {
            let grid = view.grid.borrow();
            let x = grid.cell.width * (f32::from(column) + 0.5);
            grid.origin + point(x, grid.cell.height * (f32::from(row) + 0.5))
        })
    }

    /// What the program got since the last call.
    fn input(&mut self) -> String {
        let sent = self.frames.by_ref().filter(|(channel, kind, _)| (*channel, *kind) == (7, DATA));
        String::from_utf8(sent.flat_map(|(_, _, bytes)| bytes).collect()).unwrap()
    }

    fn drag(&mut self, button: MouseButton, from: Point<Pixels>, to: Point<Pixels>, modifiers: Modifiers) {
        self.cx.simulate_mouse_down(from, button, modifiers);
        self.redraw();
        self.cx.simulate_mouse_move(to, button, modifiers);
        self.redraw();
        self.cx.simulate_mouse_up(to, button, modifiers);
        self.redraw();
    }

    fn wheel(&mut self, lines: f32) {
        let position = self.cell(2, 1);
        self.cx.simulate_event(ScrollEvent {
            position,
            delta: ScrollDelta::Lines(point(0., lines)),
            ..Default::default()
        });
        self.redraw();
    }

    /// The first row on screen and how many rows there are above the last screen.
    fn scrolled_to(&mut self) -> (u64, u64) {
        self.view.read_with(self.cx, |view, _| {
            let bar = view.grid.borrow().vt.scrollbar();
            (bar.offset, bar.total - bar.len)
        })
    }

    fn selection(&mut self) -> Option<String> {
        self.view.read_with(self.cx, |view, _| view.grid.borrow().vt.selection_text())
    }
}

fn hundred_lines() -> String {
    (0..100).map(|line| format!("line {line}\r\n")).collect()
}

#[gpui::test]
fn a_program_that_tracks_the_mouse_gets_presses_drags_and_releases_by_cell(cx: &mut TestAppContext) {
    let mut program = program(cx, "\x1b[?1002h\x1b[?1006h");
    let (from, to) = (program.cell(3, 1), program.cell(6, 2));

    for (button, name) in [(MouseButton::Left, 0), (MouseButton::Middle, 1)] {
        program.drag(button, from, to, Modifiers::default());
        let (press, drag) = (name, name + 32);
        assert_eq!(program.input(), format!("\x1b[<{press};4;2M\x1b[<{drag};7;3M\x1b[<{press};7;3m"));
    }
    assert_eq!(program.selection(), None);
}

#[gpui::test]
fn shift_keeps_the_mouse_for_selecting_text(cx: &mut TestAppContext) {
    let mut program = program(cx, "\x1b[?1002h\x1b[?1006hhello world");
    let (from, to) = (program.cell(0, 0) - point(px(3.), px(0.)), program.cell(4, 0) + point(px(3.), px(0.)));

    program.drag(MouseButton::Left, from, to, Modifiers::shift());

    assert_eq!(program.input(), "");
    assert_eq!(program.selection().as_deref(), Some("hello"));
    assert!(program.events.take().contains(&"selected".to_owned()));
}

#[gpui::test]
fn a_right_click_opens_the_menu_unless_the_pane_gives_it_to_the_program(cx: &mut TestAppContext) {
    let mut program = program(cx, "\x1b[?1002h\x1b[?1006h");
    let at = program.cell(0, 0);

    program.drag(MouseButton::Right, at, at, Modifiers::default());
    let menu = (program.events.take(), program.input());
    program.view.update(program.cx, |view, _| view.right_click_to_program = true);
    program.drag(MouseButton::Right, at, at, Modifiers::default());
    let given = (program.events.take(), program.input());

    assert_eq!(menu.0, ["menu"]);
    assert!(!menu.1.contains("\x1b[<2;1;1M"), "{:?}", menu.1);
    assert_eq!(given.0, Vec::<String>::new());
    assert!(given.1.starts_with("\x1b[<2;1;1M") && given.1.ends_with("\x1b[<2;1;1m"), "{:?}", given.1);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn a_middle_click_the_program_does_not_take_pastes_the_primary_selection(cx: &mut TestAppContext) {
    let mut program = program(cx, "");
    program.cx.update(|_, cx| cx.write_to_primary(ClipboardItem::new_string("make test".into())));
    let at = program.cell(0, 0);

    program.drag(MouseButton::Middle, at, at, Modifiers::default());

    assert_eq!(program.input(), "make test");
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn the_wheel_scrolls_history_or_types_arrows_or_reports_itself(cx: &mut TestAppContext) {
    let mut program = program(cx, &hundred_lines());
    let (bottom, _) = program.scrolled_to();

    program.wheel(4.);
    program.wheel(-1.);
    assert_eq!(program.scrolled_to().0, bottom - 3);
    assert_eq!(program.input(), "", "scrolling history is not the program's business");

    program.view.update(program.cx, |view, _| view.grid.borrow_mut().vt.write(b"\x1b[?1049h"));
    program.wheel(2.);
    program.wheel(-3.);
    assert_eq!(program.input(), "\x1b[A\x1b[A\x1b[B\x1b[B\x1b[B");

    program.view.update(program.cx, |view, _| view.grid.borrow_mut().vt.write(b"\x1b[?1000h\x1b[?1006h"));
    program.wheel(1.);
    program.wheel(-1.);
    assert_eq!(program.input(), "\x1b[<64;3;2M\x1b[<65;3;2M");
}

#[gpui::test]
fn the_scrollbar_jumps_to_a_press_and_follows_a_drag_to_either_end(cx: &mut TestAppContext) {
    // Setup
    let mut program = program(cx, &hundred_lines());
    let (bottom, last) = program.scrolled_to();
    assert_eq!(bottom, last);
    let track = program.view.read_with(program.cx, |view, _| view.grid.borrow().track.unwrap());
    let middle = track.center();
    let press = |program: &mut Program, at| {
        program.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        program.redraw();
        program.scrolled_to().0
    };
    let move_to = |program: &mut Program, at| {
        program.cx.simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
        program.redraw();
        program.scrolled_to().0
    };

    // Execute
    let jumped = press(&mut program, middle);
    let top = move_to(&mut program, point(middle.x, px(-50.)));
    let halfway = move_to(&mut program, middle);
    let end = move_to(&mut program, point(middle.x, px(900.)));
    program.cx.simulate_mouse_up(middle, MouseButton::Left, Modifiers::default());
    let released = move_to(&mut program, middle);

    // Assert
    assert!(jumped.abs_diff(last / 2) <= 1, "{jumped} of {last}");
    assert_eq!((top, halfway, end), (0, jumped, last));
    assert_eq!(released, last, "a released scrollbar no longer follows the pointer");
    assert_eq!(program.selection(), None);
    assert_eq!(program.input(), "");
}

#[gpui::test]
fn a_button_the_program_saw_pressed_is_released_to_it_during_a_selection(cx: &mut TestAppContext) {
    let mut program = program(cx, "\x1b[?1002h\x1b[?1006hhello world");
    let (from, to) = (program.cell(0, 0), program.cell(4, 0));

    program.cx.simulate_mouse_down(from, MouseButton::Middle, Modifiers::default());
    program.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::shift());
    program.redraw();
    program.input();
    program.cx.simulate_mouse_up(to, MouseButton::Middle, Modifiers::default());
    let released = program.input();
    program.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::shift());

    assert!(released.starts_with("\x1b[<") && released.ends_with(";5;1m"), "{released:?}");
    assert_eq!(program.input(), "", "the selecting button stays with the window");
}

#[gpui::test]
fn a_link_a_mod_handles_goes_to_the_mod(cx: &mut TestAppContext) {
    let mut program = program(cx, "see https://a.b/c");
    let rules: Vec<crate::links::Rule> =
        serde_json::from_value(serde_json::json!([{ "kind": "url", "pattern": "^https:" }])).unwrap();
    program.view.update(program.cx, |view, _| view.link_handlers.borrow_mut().push(("viewer".into(), rules.into())));
    let at = program.cell(8, 0);

    let follow = program.cx.update(|_, cx| Modifiers::secondary_key(cx));

    program.drag(MouseButton::Left, at, at, follow);

    assert_eq!(program.events.take(), ["link 1"]);
}
