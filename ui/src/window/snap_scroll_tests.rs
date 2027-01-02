/// A mod with a `SnapScroll` whose items are the shared value `items`. A press of the button of an item sets `pressed`.
///
/// It runs the commands that `snap` sends, and adds what `snapPosition` returns to `positions` when it changes.
const SNAP_PROBE: &str = r#"
    import { View, div } from "gpui-kit";
    import { Button, TextView, v_flex } from "gpui-base";
    import { SnapScroll, snapBy, snapPosition, snapTo } from "egregore";
    import { nextCommand, props, setShared, shared } from "herdr";

    const child = (item) => v_flex().id(`child-${item}`).size_full()
      .child(TextView.markdown("text", item === "long" ? "A [link](https://acme.example).\n\n".repeat(400) : item))
      .child(Button.new(`press-${item}`).size(40).on_click(() => setShared("pressed", item)).child("Press"));

    export default class SnapProbe extends View {
      init(_props, cx) {
        this.positions = [];
        if (props()?.other) return;
        cx.spawn(async (cx) => {
          for (;;) {
            const { act, args } = JSON.parse(await nextCommand());
            try {
              setShared("returned", { value: { snapBy, snapTo }[act]("area", ...args) });
            } catch (error) {
              setShared("returned", { error: error.message });
            }
            cx.notify();
          }
        });
      }
      render() {
        if (props()?.other) return div();
        const items = shared("items");
        const position = snapPosition("area");
        if (JSON.stringify(position) !== JSON.stringify(this.positions.at(-1))) {
          this.positions.push(position);
          setShared("positions", [...this.positions]);
        }
        const keys = shared("keys") ?? items;
        return div().size_full().child(SnapScroll.new("area", { items: keys }).children(items.map(child)));
      }
    }"#;

/// Opens the probe in a pane of 800 x 600 px, with the items `items`.
fn open_snap_probe<'a>(
    cx: &'a mut gpui::TestAppContext,
    items: &[&str],
) -> (gpui::Entity<super::AppWindow>, &'a mut gpui::VisualTestContext) {
    use serde_json::json;
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none", "children": [
        { "id": "main", "type": "block", "content": { "tab": "active" } },
    ] });
    crate::mods::set_shared("items".into(), json!(items));
    let (view, cx) = open_window(cx, "snap-probe", SNAP_PROBE, layout);
    cx.simulate_resize(gpui::size(gpui::px(800.), gpui::px(600.)));
    view.update_in(cx, |this, window, cx| {
        let content = |props| super::Content::Mod { name: "snap-probe".into(), props };
        let mut tab = super::Tab::with_pane("a", "", super::Node::block("pa", content(json!({}))));
        this.model.add_space("s1", "one", "", tab.clone());
        tab = super::Tab::with_pane("b", "", super::Node::block("pb", content(json!({ "other": true }))));
        this.model.spaces[0].tabs.push(tab);
        this.sync(window, cx);
    });
    wait_for(cx, "the first item", || snap_positions().last().filter(|last| !last["at"].is_null()).cloned());
    draw_until_still(cx);
    (view, cx)
}

fn snap_positions() -> Vec<serde_json::Value> {
    crate::mods::shared("positions").and_then(|positions| positions.as_array().cloned()).unwrap_or_default()
}

fn last_snap_position() -> serde_json::Value {
    snap_positions().last().cloned().unwrap()
}

fn resting_on(item: &str) -> serde_json::Value {
    serde_json::json!({ "at": item, "to": item, "moving": false })
}

/// Has the probe call `act` with these arguments after the id, and returns what the call gave.
fn snap(cx: &mut gpui::VisualTestContext, act: &str, args: serde_json::Value) -> serde_json::Value {
    let command = serde_json::json!({ "act": act, "args": args });
    assert!(crate::mods::send_command("snap-probe", &command.to_string()));
    cx.run_until_parked();
    crate::mods::shared("returned").unwrap()
}

/// Draws a frame `ms` milliseconds after the one before.
fn frame_after(cx: &mut gpui::VisualTestContext, ms: u64) {
    cx.executor().advance_clock(std::time::Duration::from_millis(ms));
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
}

/// Draws frames for longer than any movement takes.
fn slide_to_rest(cx: &mut gpui::VisualTestContext) {
    for _ in 0..5 {
        frame_after(cx, 160);
    }
}

fn child_top(cx: &mut gpui::VisualTestContext, item: &str) -> Option<f32> {
    drawn(cx, &format!("child-{item}")).map(|bounds| f32::from(bounds.top()))
}

fn scroll_over_area(cx: &mut gpui::VisualTestContext, delta: gpui::ScrollDelta, touch_phase: gpui::TouchPhase) {
    let position = gpui::point(gpui::px(400.), gpui::px(300.));
    cx.simulate_event(gpui::ScrollEvent { position, delta, touch_phase, ..Default::default() });
}

#[test]
fn a_slide_draws_both_items_one_above_the_other_and_tells_the_mod_where_it_is() {
    in_own_process("snap_slides");
}

#[gpui::test]
fn snap_slides(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("snap_slides") {
        return;
    }
    // Setup
    let (_view, cx) = open_snap_probe(cx, &["a", "b", "c"]);
    let (before, at_rest) = (snap_positions().len(), ["a", "b"].map(|item| child_top(cx, item)));

    // Execute
    let to = snap(cx, "snapBy", json!([1]));
    frame_after(cx, 0);
    frame_after(cx, 50);
    let quarter = ["a", "b", "c"].map(|item| child_top(cx, item));
    frame_after(cx, 50);
    let past_the_middle = last_snap_position();
    slide_to_rest(cx);

    // Assert: a sine curve covers a quarter of the way in a third of the time.
    assert_eq!((to, at_rest), (json!({ "value": "b" }), [Some(0.), None]));
    assert_eq!(quarter, [Some(-150.), Some(450.), None]);
    assert_eq!(past_the_middle, json!({ "at": "b", "to": "b", "moving": true }));
    assert_eq!(["a", "b", "c"].map(|item| child_top(cx, item)), [None, Some(0.), None]);
    draw_until_still(cx);
    let told = snap_positions().split_off(before);
    assert_eq!(told, [json!({ "at": "a", "to": "b", "moving": true }), past_the_middle, resting_on("b")]);
}

#[test]
fn a_notch_slides_one_item_and_a_touchpad_pulls_the_area_with_it() {
    in_own_process("snap_wheel");
}

#[gpui::test]
fn snap_wheel(cx: &mut gpui::TestAppContext) {
    use gpui::{ScrollDelta, TouchPhase, point, px};
    if !running_alone("snap_wheel") {
        return;
    }
    // Setup
    let (_view, cx) = open_snap_probe(cx, &["a", "b", "c", "d", "e"]);
    let pixels = |x: f32, y: f32| ScrollDelta::Pixels(point(px(x), px(y)));

    // Execute and Assert: a burst of notches, one more, a swipe sideways, a pull that ends without an event, and a cancelled one.
    for (notches, wanted) in [(3, "b"), (1, "c"), (1, "d")] {
        for _ in 0..notches {
            scroll_over_area(cx, ScrollDelta::Lines(point(0., -3.)), TouchPhase::Moved);
            frame_after(cx, 60);
        }
        slide_to_rest(cx);
        assert_eq!(last_snap_position(), resting_on(wanted));
    }
    scroll_over_area(cx, pixels(-200., -150.), TouchPhase::Moved);
    frame_after(cx, 0);
    assert_eq!(child_top(cx, "d"), Some(0.));
    scroll_over_area(cx, pixels(0., 150.), TouchPhase::Moved);
    frame_after(cx, 10);
    assert_eq!(["c", "d"].map(|item| child_top(cx, item)), [Some(-450.), Some(150.)]);
    slide_to_rest(cx);
    assert_eq!(last_snap_position(), resting_on("c"));
    scroll_over_area(cx, pixels(0., -400.), TouchPhase::Started);
    scroll_over_area(cx, pixels(0., 0.), TouchPhase::Cancelled);
    slide_to_rest(cx);
    assert_eq!(last_snap_position(), resting_on("c"));
}

#[test]
fn a_swipe_with_momentum_goes_one_item_on_and_the_next_swipe_does_not_wait_for_its_end() {
    in_own_process("snap_momentum");
}

#[gpui::test]
fn snap_momentum(cx: &mut gpui::TestAppContext) {
    use gpui::{ScrollDelta, TouchPhase, point, px};
    if !running_alone("snap_momentum") {
        return;
    }
    // Setup
    let (_view, cx) = open_snap_probe(cx, &["a", "b", "c", "d", "e"]);
    let touch = |cx: &mut gpui::VisualTestContext, touch_phase: TouchPhase, y: f32| {
        scroll_over_area(cx, ScrollDelta::Pixels(point(px(0.), px(y))), touch_phase);
        frame_after(cx, 16);
    };
    let swipe = |cx: &mut gpui::VisualTestContext| {
        touch(cx, TouchPhase::Started, -20.);
        touch(cx, TouchPhase::Moved, -150.);
        touch(cx, TouchPhase::Ended, 0.);
        for _ in 0..20 {
            touch(cx, TouchPhase::Moved, -100.);
        }
        last_snap_position()
    };

    // Execute
    let resting = [swipe(cx), swipe(cx)];

    // Assert
    assert_eq!(resting, ["b", "c"].map(resting_on));
}

#[test]
fn tab_reaches_no_button_of_an_item_that_is_off_screen() {
    in_own_process("snap_tab_stops");
}

#[gpui::test]
fn snap_tab_stops(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("snap_tab_stops") {
        return;
    }
    // Setup
    let (_view, cx) = open_snap_probe(cx, &["a", "b", "c"]);
    snap(cx, "snapBy", json!([1]));
    slide_to_rest(cx);

    // Execute: more tabs than the window has buttons.
    let mut pressed = std::collections::BTreeSet::new();
    for _ in 0..6 {
        cx.update(|window, cx| window.focus_next(cx));
        frame_after(cx, 0);
        press_key(cx, "enter");
        cx.run_until_parked();
        pressed.extend(crate::mods::shared("pressed").and_then(|item| item.as_str().map(str::to_owned)));
    }

    // Assert
    assert_eq!(pressed.into_iter().collect::<Vec<_>>(), ["b"]);
}

#[test]
fn an_area_keeps_its_item_while_its_tab_is_hidden_and_when_items_come_before_it() {
    in_own_process("snap_keeps_item");
}

#[gpui::test]
fn snap_keeps_item(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("snap_keeps_item") {
        return;
    }
    // Setup
    let (view, cx) = open_snap_probe(cx, &["a", "b", "c"]);
    snap(cx, "snapTo", json!(["b", "instant"]));
    slide_to_rest(cx);
    let show_tab = |cx: &mut gpui::VisualTestContext, id: &str| {
        script(&view, cx, "tab.select", json!({ "id": id }));
        frame_after(cx, 0);
        draw_until_still(cx);
    };

    // Execute
    show_tab(cx, "b");
    let hidden = child_top(cx, "b");
    show_tab(cx, "a");
    let shown_again = child_top(cx, "b");
    crate::mods::set_shared("items".into(), json!(["x", "y", "a", "b", "c"]));
    frame_after(cx, 0);
    let after_additions = child_top(cx, "b");
    crate::mods::set_shared("items".into(), json!(["x", "y", "a", "c"]));
    frame_after(cx, 0);
    draw_until_still(cx);

    // Assert: the item with its index takes the place of one that left.
    assert_eq!((hidden, shown_again, after_additions), (None, Some(0.), Some(0.)));
    assert_eq!((child_top(cx, "c"), last_snap_position()), (Some(0.), resting_on("c")));
}

#[test]
fn wrong_arguments_and_items_that_do_not_match_the_children_are_refused_with_a_message() {
    in_own_process("snap_refusals");
}

#[gpui::test]
fn snap_refusals(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("snap_refusals") {
        return;
    }
    // Setup
    let (_view, cx) = open_snap_probe(cx, &["a", "b"]);

    // Execute and Assert
    for (act, args, message) in [
        ("snapBy", json!([2]), "a direction is 1 or -1"),
        ("snapTo", json!(["z", "smooth"]), "the area \"area\" has no item \"z\""),
        ("snapTo", json!(["b", "fast"]), "a behavior is \"smooth\" or \"instant\", not \"fast\""),
    ] {
        let returned = snap(cx, act, args);
        assert!(returned["error"].as_str().is_some_and(|error| error.contains(message)), "{returned}");
    }
    assert_eq!(snap(cx, "snapBy", json!([-1])), json!({ "value": null }));
    for keys in [json!(["a"]), json!(["a", "a"]), json!([1, 2])] {
        crate::mods::set_shared("keys".into(), keys.clone());
        frame_after(cx, 0);
        assert!(cx.debug_bounds("snap-scroll-refused").is_some(), "{keys}");
    }
}

#[test]
fn a_long_text_is_drawn_in_the_first_frame_that_shows_its_item() {
    in_own_process("snap_long_text");
}

#[gpui::test]
fn snap_long_text(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("snap_long_text") {
        return;
    }
    // Setup
    let (_view, cx) = open_snap_probe(cx, &["a", "long"]);
    let links = |cx: &mut gpui::VisualTestContext| cx.update(|window, _| window.painted_underlines().len());
    wait_for(cx, "the text to be parsed", || Some(()));
    let before = links(cx);

    // Execute
    snap(cx, "snapBy", json!([1]));
    frame_after(cx, 0);
    frame_after(cx, 75);

    // Assert
    assert!(before == 0 && links(cx) > 5, "{before} and {} links", links(cx));
}

#[test]
fn with_reduced_motion_the_next_item_rests_after_one_frame() {
    in_own_process("snap_reduced_motion");
}

#[gpui::test]
fn snap_reduced_motion(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("snap_reduced_motion") {
        return;
    }
    // Setup
    let (_view, cx) = open_snap_probe(cx, &["a", "b", "c", "d"]);
    cx.update(|_, cx| cx.set_reduce_motion(true));

    // Execute
    snap(cx, "snapBy", json!([1]));
    frame_after(cx, 0);
    let after_a_step = child_top(cx, "b");
    snap(cx, "snapTo", json!(["d", "smooth"]));
    frame_after(cx, 0);

    // Assert
    assert_eq!((after_a_step, child_top(cx, "d")), (Some(0.), Some(0.)));
    assert!(snap_positions().iter().all(|position| position["moving"] == json!(false)));
}
