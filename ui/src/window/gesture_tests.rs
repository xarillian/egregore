fn redraw(cx: &mut gpui::VisualTestContext) {
    cx.run_until_parked();
    for _ in 0..2 {
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}

/// Presses at `from`, moves to `to` in two steps, and releases there.
fn drag_mouse(cx: &mut gpui::VisualTestContext, from: gpui::Point<gpui::Pixels>, to: gpui::Point<gpui::Pixels>) {
    use gpui::{Modifiers, MouseButton};
    cx.simulate_mouse_move(from, None, Modifiers::default());
    redraw(cx);
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    redraw(cx);
    for at in [gpui::point((from.x + to.x) / 2., (from.y + to.y) / 2.), to] {
        cx.simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
        redraw(cx);
    }
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    redraw(cx);
}

/// A mod whose content is always `width` by `height` px.
fn fixed_size_mod(width: u32, height: u32) -> String {
    format!(
        r#"import {{ View, div }} from "gpui-kit";
export default class Fixed extends View {{ render() {{ return div().w({width}).h({height}); }} }}"#
    )
}

#[test]
fn a_pane_dragged_by_its_grip_lands_beside_or_in_place_of_the_pane_under_the_pointer() {
    in_own_process("pane_drag_gesture");
}

#[gpui::test]
fn pane_drag_gesture(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px};
    if !running_alone("pane_drag_gesture") {
        return;
    }
    // Setup
    let (view, cx) = open_tabs(cx, &["a"]);
    cx.simulate_resize(gpui::size(px(800.), px(500.)));
    let split = |cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |this, window, cx| {
            let mut root = crate::model::pane("p-a", "t-a");
            root.split("p-a", super::Axis::Row, crate::model::pane("p-b", "t-b"), "row".into());
            this.model.tab_mut("a").unwrap().root = root;
            this.sync(window, cx);
        });
        redraw(cx);
    };
    let bounds = |pane: &str, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, _| *this.bounds.borrow().get(pane).unwrap())
    };
    let panes = |cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, _| {
            let root = &this.model.active_tab().unwrap().root;
            let holder = root.walk().into_iter().find(|node| node.children().len() == 2).unwrap();
            let ids: Vec<&str> = holder.children().iter().map(|pane| pane.id.as_str()).collect();
            (holder.axis(), ids.join(" "))
        })
    };
    let (row, column) = (Some(super::Axis::Row), Some(super::Axis::Column));

    // A share of the target pane's width and height, and what a drop there makes.
    for (x, y, axis, order) in [
        (0.5, 0.5, row, "p-b p-a"),
        (0.95, 0.5, row, "p-b p-a"),
        (0.05, 0.5, row, "p-a p-b"),
        (0.5, 0.95, column, "p-b p-a"),
        (0.5, 0.05, column, "p-a p-b"),
    ] {
        split(cx);
        let (from, onto) = (bounds("p-a", cx), bounds("p-b", cx));
        let grip = point(from.center().x, from.top() + px(9.));
        let drop = point(onto.left() + onto.size.width * x, onto.top() + onto.size.height * y);

        // Execute
        drag_mouse(cx, grip, drop);

        // Assert
        assert_eq!(panes(cx), (axis, order.into()), "dropped at {x}, {y}");
    }

    split(cx);
    let from = bounds("p-a", cx);
    let grip = point(from.center().x, from.top() + px(9.));
    drag_mouse(cx, grip, point(px(-5.), px(-5.)));
    assert_eq!(panes(cx), (row, "p-a p-b".into()), "outside every pane nothing moves");
    let below = point(from.center().x, from.center().y);
    let onto = bounds("p-b", cx).center();
    drag_mouse(cx, below, onto);
    assert_eq!(panes(cx), (row, "p-a p-b".into()), "only the grip drags a pane");
}

#[test]
fn a_dragged_floating_block_snaps_to_the_nearest_edge_and_stays_there() {
    in_own_process("float_drag_gesture");
}

#[gpui::test]
fn float_drag_gesture(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px};
    use serde_json::json;
    if !running_alone("float_drag_gesture") {
        return;
    }
    // Setup
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none", "children": [
        { "id": "owner", "type": "block", "content": { "mod": "badge" }, "floating": [
            { "id": "badge", "edge": "right", "align": "center", "content": { "mod": "badge" } }
        ] }
    ]});
    let (view, cx) = open_window(cx, "badge", &fixed_size_mod(60, 30), layout);
    cx.simulate_resize(gpui::size(px(800.), px(500.)));
    redraw(cx);
    let badge = |cx: &mut gpui::VisualTestContext| view.update(cx, |this, _| this.float_status()["badge"].clone());
    let at = |status: &serde_json::Value| -> Vec<f32> { serde_json::from_value(status["bounds"].clone()).unwrap() };
    let owner = view.update(cx, |this, _| *this.bounds.borrow().get("owner").unwrap());
    let (right, bottom) = (f32::from(owner.right()), f32::from(owner.bottom()));

    // The content, 5 px above and below it, and a 1 px border.
    let start = badge(cx);
    let [x, y, width, height] = at(&start)[..] else { panic!("four numbers") };
    assert_eq!((width, height), (62., 42.));
    assert_eq!(x, right - 12. - width);
    assert_eq!((start["edge"].as_str(), start["align"].as_str()), (Some("right"), Some("center")));
    let grab = point(px(x + 10.), px(y + 10.));

    // A press that barely moves is a click.
    drag_mouse(cx, grab, grab + point(px(3.), px(0.)));
    assert_eq!(badge(cx)["edge"], "right");

    // Execute
    drag_mouse(cx, grab, point(px(60.), px(bottom - 30.)));

    // Assert
    let dropped = badge(cx);
    assert_eq!((dropped["edge"].as_str(), dropped["align"].as_str()), (Some("bottom"), Some("start")));
    assert_eq!((dropped["dragging"].as_bool(), dropped["vertical"].as_bool()), (Some(false), Some(false)));
    assert_eq!(at(&dropped)[..2], [12., bottom - 12. - height]);
    view.update(cx, |this, _| {
        let float = this.chrome.find("owner").unwrap().floating[0].clone();
        assert_eq!((float.edge, float.align), (crate::layout::Edge::Bottom, crate::layout::Align::Start));
    });
}

#[test]
fn a_floating_block_without_a_frame_is_as_large_as_its_content_and_cannot_be_dragged() {
    in_own_process("unframed_float");
}

#[gpui::test]
fn unframed_float(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px};
    use serde_json::json;
    if !running_alone("unframed_float") {
        return;
    }
    // Setup
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none", "children": [
        { "id": "owner", "type": "block", "content": { "mod": "badge" }, "floating": [
            { "id": "badge", "edge": "bottom", "frame": "none", "content": { "mod": "badge" } }
        ] }
    ]});
    let (view, cx) = open_window(cx, "badge", &fixed_size_mod(60, 30), layout);
    cx.simulate_resize(gpui::size(px(800.), px(500.)));
    redraw(cx);
    let badge = |cx: &mut gpui::VisualTestContext| view.update(cx, |this, _| this.float_status()["badge"].clone());
    let start = badge(cx);
    let [x, y, width, height]: [f32; 4] = serde_json::from_value(start["bounds"].clone()).unwrap();

    // Execute
    drag_mouse(cx, point(px(x + 10.), px(y + 10.)), point(px(20.), px(200.)));

    // Assert: the block is where it was, and only the hover differs.
    let dragged = badge(cx);
    assert_eq!((width, height), (60., 30.));
    assert_eq!((&dragged["edge"], &dragged["bounds"]), (&start["edge"], &start["bounds"]));
    assert_eq!(dragged["dragging"], false);
}

#[test]
fn a_floating_block_that_peeks_frames_only_the_part_of_its_content_that_shows() {
    in_own_process("peeking_float");
}

#[gpui::test]
fn peeking_float(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("peeking_float") {
        return;
    }
    // Setup
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none", "children": [
        { "id": "owner", "type": "block", "content": { "mod": "badge" }, "floating": [
            { "id": "badge", "edge": "right", "align": "center", "peek": 20, "content": { "mod": "badge" } }
        ] }
    ]});

    // Execute
    let (view, cx) = open_window(cx, "badge", &fixed_size_mod(60, 30), layout);
    redraw(cx);

    // Assert: 20 px of the content, its full height with 5 px above and below, and a 1 px border.
    let shown = view.update(cx, |this, _| this.float_status()["badge"]["bounds"].clone());
    assert_eq!((shown[2].as_f64(), shown[3].as_f64()), (Some(22.), Some(42.)), "{shown}");
}

#[test]
fn a_floating_block_whose_mod_fails_to_load_shows_why_in_its_frame() {
    in_own_process("failed_float");
}

#[gpui::test]
fn failed_float(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("failed_float") {
        return;
    }
    // Setup
    let broken = crate::mods::app_dir().join("mods/broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("mod.json"), r#"{ "place": "none" }"#).unwrap();
    std::fs::write(broken.join("main.js"), "not javascript").unwrap();
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none", "children": [
        { "id": "owner", "type": "block", "content": { "mod": "badge" }, "floating": [
            { "id": "badge", "edge": "right", "align": "center", "content": { "mod": "broken" } }
        ] }
    ]});

    // Execute
    let (view, cx) = open_window(cx, "badge", &fixed_size_mod(60, 30), layout);
    redraw(cx);

    // Assert
    let shown = view.update(cx, |this, _| this.float_status()["badge"]["bounds"].clone());
    let (width, height) = (shown[2].as_f64().unwrap(), shown[3].as_f64().unwrap());
    assert!(width > 100. && height > 12., "the error is not on screen: {shown}");
}

#[test]
fn an_overlay_has_a_2_px_frame_unless_it_asks_for_none() {
    in_own_process("overlay_frame");
}

#[gpui::test]
fn overlay_frame(cx: &mut gpui::TestAppContext) {
    use gpui::{px, size};
    use serde_json::json;
    if !running_alone("overlay_frame") {
        return;
    }
    // Setup
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none", "children": [] });
    let (view, cx) = open_window(cx, "notes", &fixed_size_mod(200, 100), layout);

    // Execute
    for (id, frame) in [("framed", "dialog"), ("bare", "none")] {
        let spec = json!({ "kind": "window", "key": id, "width": 200, "height": 100, "frame": frame,
            "layout": { "id": "inside", "type": "block", "content": { "mod": "notes" } } });
        view.update_in(cx, |this, window, cx| this.open_overlay(id.into(), spec, window, cx));
        redraw(cx);
    }

    // Assert
    let inside = |id: &str, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, _| this.bounds.borrow().get(&format!("ov{id}/inside")).unwrap().size)
    };
    assert_eq!(inside("framed", cx), size(px(196.), px(96.)));
    assert_eq!(inside("bare", cx), size(px(200.), px(100.)));
}

#[test]
fn the_setup_window_opens_in_the_persons_theme() {
    in_own_process("setup_look");
}

#[gpui::test]
fn setup_look(cx: &mut gpui::TestAppContext) {
    if !running_alone("setup_look") {
        return;
    }
    // Setup
    std::fs::create_dir_all(crate::mods::app_dir()).unwrap();
    std::fs::write(crate::settings::path(), r#"{ "theme": "paper" }"#).unwrap();
    cx.update(crate::mods::init);
    let background = |cx: &mut gpui::TestAppContext| cx.update(|cx| gpui_base::Theme::global(cx).tokens.colors.background);
    let before = background(cx);
    let (_sender, requests) = async_channel::unbounded();

    // Execute
    cx.update(|cx| crate::setup::open(crate::setup::Need::Install, requests, cx));

    // Assert
    assert_eq!(cx.windows().len(), 1);
    assert_eq!(crate::settings::get().theme, "paper");
    assert_ne!(background(cx), before, "the kit's widgets keep the earlier theme");
}

#[test]
fn a_window_moves_where_it_is_dragged_and_opens_there_again() {
    in_own_process("window_drag_gesture");
}

#[gpui::test]
fn window_drag_gesture(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px, size};
    use serde_json::json;
    if !running_alone("window_drag_gesture") {
        return;
    }
    // Setup
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none", "children": [] });
    let (view, cx) = open_window(cx, "notes", &fixed_size_mod(200, 100), layout);
    cx.simulate_resize(size(px(800.), px(500.)));
    let open = |id: &str, cx: &mut gpui::VisualTestContext| {
        let spec = json!({ "kind": "window", "mod": "notes", "key": id, "width": 200, "height": 100 });
        view.update_in(cx, |this, window, cx| this.open_overlay(id.into(), spec, window, cx));
        redraw(cx);
    };
    let bounds = |id: &str, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, _| *this.bounds.borrow().get(&format!("overlay:{id}")).unwrap())
    };
    open("one", cx);
    let centered = bounds("one", cx);
    let near = |a: gpui::Point<gpui::Pixels>, b: gpui::Point<gpui::Pixels>| {
        assert!((a.x - b.x).abs() < px(0.01) && (a.y - b.y).abs() < px(0.01), "{a:?} is not {b:?}");
    };
    near(centered.center(), point(px(400.), px(250.)));

    // Execute
    let grab = centered.origin + point(px(20.), px(20.));
    drag_mouse(cx, grab, grab + point(px(-150.), px(-90.)));

    // Assert
    let moved = centered.origin + point(px(-150.), px(-90.));
    near(bounds("one", cx).origin, moved);
    view.update_in(cx, |this, window, cx| this.close_overlay("one", window, cx));
    open("one", cx);
    near(bounds("one", cx).origin, moved);

    // A window dragged out keeps 48 px on screen.
    let grab = moved + point(px(20.), px(20.));
    drag_mouse(cx, grab, point(px(1500.), px(900.)));
    near(bounds("one", cx).origin, point(px(752.), px(452.)));

    // The window pressed last is on top.
    open("two", cx);
    assert_eq!(open_overlays(&view, cx), ["one", "two"]);
    cx.simulate_click(point(px(770.), px(470.)), gpui::Modifiers::default());
    assert_eq!(open_overlays(&view, cx), ["two", "one"]);
}

#[test]
fn a_divider_between_weighted_blocks_shares_their_weight_out_again() {
    in_own_process("weighted_divider_drag");
}

#[gpui::test]
fn weighted_divider_drag(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px, size};
    use serde_json::json;
    if !running_alone("weighted_divider_drag") {
        return;
    }
    let weights = |view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, _| {
            let weight = |node: &super::Node| match node.size {
                Some(super::Span::Weight { weight }) => weight,
                other => panic!("no weight: {other:?}"),
            };
            [weight(&this.chrome.children()[0]), weight(&this.chrome.children()[1])]
        })
    };
    let block = |id: &str, weight: u32| json!({ "id": id, "type": "block", "size": { "weight": weight }, "content": { "mod": "side" } });
    let layout = json!({ "id": "split", "type": "column", "titlebar": "none", "divider": { "color": "border" },
        "children": [block("top", 1), block("bottom", 3)] });
    let (view, cx) = open_window(cx, "side", "export default () => null;", layout);
    cx.simulate_resize(size(px(400.), px(401.)));
    redraw(cx);
    let top = view.update(cx, |this, _| *this.bounds.borrow().get("top").unwrap());
    assert_eq!(top.size.height, px(100.));

    drag_mouse(cx, point(px(200.), top.bottom()), point(px(200.), top.top() + px(300.)));
    assert_eq!(weights(&view, cx), [3., 1.]);

    drag_mouse(cx, point(px(200.), top.top() + px(300.)), point(px(200.), px(2.)));
    let [top_weight, bottom_weight] = weights(&view, cx);
    assert!((top_weight - 0.24).abs() < 0.001, "24 px of 400 stay: {top_weight}");
    assert!((top_weight + bottom_weight - 4.).abs() < 0.001);
}

#[test]
fn the_neighbor_in_a_direction_is_the_closest_then_the_most_recent_then_the_widest_overlap() {
    use gpui::{Bounds, point, px, size};
    let at = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    let panes = [
        ("left", at(0., 100., 99., 100.)),
        ("above", at(100., 0., 100., 99.)),
        ("near-small", at(201., 100., 50., 30.)),
        ("near-large", at(201., 131., 50., 69.)),
        ("far", at(260., 100., 100., 100.)),
        ("below", at(100., 201., 100., 100.)),
        ("diagonal", at(201., 201., 100., 100.)),
    ];
    let nearest = |dir: &str, history: &[&str]| {
        let history: Vec<String> = history.iter().map(|id| id.to_string()).collect();
        super::nearest(at(100., 100., 100., 100.), dir, panes.map(|(id, b)| (id.to_owned(), b)), &history)
    };

    assert_eq!(nearest("left", &[]).as_deref(), Some("left"));
    assert_eq!(nearest("up", &[]).as_deref(), Some("above"));
    assert_eq!(nearest("down", &[]).as_deref(), Some("below"));
    assert_eq!(nearest("right", &[]).as_deref(), Some("near-large"));
    assert_eq!(nearest("right", &["near-small", "far"]).as_deref(), Some("near-small"));
    assert_eq!(nearest("right", &["near-small", "near-large"]).as_deref(), Some("near-large"));
}

#[test]
fn a_terminal_is_adopted_only_while_it_runs_and_its_labels_name_the_place() {
    use serde_json::json;
    let record = |state: &str, space: &str, tab: &str| {
        json!({ "state": state, "labels": { "herdr.space": space, "herdr.tab": tab } })
    };

    assert!(super::adoptable(&record("live", "s1", "t1"), "s1", Some("t1"), None));
    assert!(super::adoptable(&record("live", "s1", ""), "s1", None, None));
    for (record, tab) in [
        (record("finished", "s1", "t1"), Some("t1")),
        (record("live", "s2", "t1"), Some("t1")),
        (record("live", "s1", "t2"), Some("t1")),
        (record("live", "s1", ""), Some("t1")),
        (record("live", "s1", "t1"), None),
    ] {
        assert!(!super::adoptable(&record, "s1", tab, None), "{record} in {tab:?}");
    }
}

#[test]
fn a_divider_lights_up_while_it_is_dragged_and_not_for_a_pointer_that_left_the_window() {
    in_own_process("divider_colors");
}

#[gpui::test]
fn divider_colors(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px, size};
    use serde_json::json;
    if !running_alone("divider_colors") {
        return;
    }
    // Setup
    let block = |id: &str| json!({ "id": id, "type": "block", "content": { "mod": "side" } });
    let layout = json!({ "id": "split", "type": "row", "titlebar": "none",
        "divider": { "color": "#010203", "hover": "#040506", "active": "#070809" }, "children": [block("left"), block("right")] });
    let (view, cx) = open_window(cx, "side", "export default () => null;", layout);
    cx.simulate_resize(size(px(401.), px(300.)));
    redraw(cx);
    let left = view.update(cx, |this, _| *this.bounds.borrow().get("left").unwrap());
    let divider = point(left.right(), px(150.));
    let color = |cx: &mut gpui::VisualTestContext| {
        redraw(cx);
        let quads = cx.update(|window, _| window.painted_quads());
        ["#010203", "#040506", "#070809"].into_iter().find(|name| {
            let color = gpui::Rgba::try_from(*name).unwrap();
            quads.iter().any(|quad| quad.background == gpui::Hsla::from(color).into())
        })
    };

    // Execute, assert
    cx.simulate_mouse_move(point(px(50.), px(150.)), None, Modifiers::default());
    assert_eq!(color(cx), Some("#010203"), "the pointer is in a block");
    // The test window is never hovered. On macOS a window is not asked whether it is.
    cx.simulate_mouse_move(divider, None, Modifiers::default());
    assert_eq!(color(cx), Some(if cfg!(target_os = "macos") { "#040506" } else { "#010203" }));
    cx.simulate_mouse_down(divider, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(divider + point(px(20.), px(0.)), MouseButton::Left, Modifiers::default());
    assert_eq!(color(cx), Some("#070809"));
    cx.simulate_mouse_up(divider + point(px(20.), px(0.)), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(point(px(50.), px(150.)), None, Modifiers::default());
    assert_eq!(color(cx), Some("#010203"), "let go and left");
}

#[test]
fn a_window_is_dragged_by_its_mods_and_not_by_its_terminals() {
    in_own_process("window_with_terminal_drag");
}

#[gpui::test]
fn window_with_terminal_drag(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px, size};
    use serde_json::json;
    if !running_alone("window_with_terminal_drag") {
        return;
    }
    // Setup: a window with a terminal on its left and a mod on its right.
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none", "children": [] });
    let (view, cx) = open_window(cx, "notes", &fixed_size_mod(200, 200), layout);
    cx.simulate_resize(size(px(1000.), px(600.)));
    let spec = json!({ "kind": "window", "width": 400, "height": 200, "layout": {
        "id": "inside", "type": "row", "children": [
            { "id": "shell", "type": "block", "size": { "px": 200 }, "content": { "terminal": "t9" } },
            { "id": "note", "type": "block", "size": { "px": 200 }, "content": { "mod": "notes" } }
        ] } });
    view.update_in(cx, |this, window, cx| {
        this.live.insert("t9".into(), json!({}));
        this.open_overlay("both".into(), spec, window, cx);
        this.sync(window, cx);
    });
    redraw(cx);
    let origin = |cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, _| this.bounds.borrow().get("overlay:both").unwrap().origin)
    };
    let start = origin(cx);

    // Execute
    let in_terminal = start + point(px(100.), px(100.));
    drag_mouse(cx, in_terminal, in_terminal + point(px(60.), px(40.)));
    let after_terminal = origin(cx);
    let in_mod = start + point(px(300.), px(100.));
    drag_mouse(cx, in_mod, in_mod + point(px(60.), px(40.)));
    let after_mod = origin(cx);

    // Assert
    assert_eq!(after_terminal, start);
    assert_eq!(after_mod, start + point(px(60.), px(40.)));
}
