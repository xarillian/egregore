/// Drags the divider `id` by (`x`, `y`) px, and returns how far it moved.
fn drag_divider(cx: &mut gpui::VisualTestContext, id: &str, x: f32, y: f32) -> (f32, f32) {
    let from = once_drawn(cx, id);
    drag_mouse(cx, from.center(), from.center() + gpui::point(gpui::px(x), gpui::px(y)));
    tick(cx);
    let to = drawn(cx, id).unwrap();
    (f32::from(to.left() - from.left()), f32::from(to.top() - from.top()))
}

fn double_click(cx: &mut gpui::VisualTestContext, id: &str) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    let position = once_drawn(cx, id).center();
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    for click_count in [1, 2] {
        cx.simulate_event(MouseDownEvent { button, position, modifiers, click_count, first_mouse: false });
        cx.simulate_event(MouseUpEvent { button, position, modifiers, click_count });
    }
    tick(cx);
}

fn width_of(cx: &mut gpui::VisualTestContext, id: &str) -> f32 {
    f32::from(once_drawn(cx, id).size.width)
}

fn resize(cx: &mut gpui::VisualTestContext, width: f32) {
    cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(1000.)));
    tick(cx);
    tick(cx);
}

#[test]
fn the_sidebar_of_the_shipped_layout_is_resized() {
    in_own_process("divider_sidebar");
}

#[gpui::test]
fn divider_sidebar(cx: &mut gpui::TestAppContext) {
    if !running_alone("divider_sidebar") {
        return;
    }
    // Setup
    let layout = serde_json::from_str(include_str!("../../defaults/layouts/main.json")).unwrap();
    let (view, cx) = open_window(cx, "viewer", "export default () => null;", layout);
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(900.)));
    redraw(cx);
    let sidebar = |cx: &mut gpui::VisualTestContext| view.update(cx, |this, _| this.bounds.borrow()["sidebar"]);
    let usual = sidebar(cx);

    // Execute
    let border = gpui::point(usual.right(), gpui::px(600.));
    drag_mouse(cx, border, border + gpui::point(gpui::px(100.), gpui::px(0.)));

    // Assert
    assert_eq!(sidebar(cx).size.width, usual.size.width + gpui::px(100.));
}

#[test]
fn the_queue_on_home_keeps_the_width_of_a_drag_until_a_double_click() {
    with_a_runtime_dir("divider_home_queue");
}

#[gpui::test]
fn divider_home_queue(cx: &mut gpui::TestAppContext) {
    if !running_alone("divider_home_queue") {
        return;
    }
    // Setup
    let (view, _daemon, cx) = open_home(cx, two_queued(), Vec::new());
    let usual = width_of(cx, "home-desk");
    let open = |cx: &mut gpui::VisualTestContext, name: &str| {
        script(&view, cx, "page.open", serde_json::json!({ "name": name }));
        tick(cx);
    };

    // Execute
    drag_divider(cx, "divider-desk", -90., 0.);
    let wider = width_of(cx, "home-desk");
    open(cx, "Metrics");
    open(cx, "Home");
    let shown_again = width_of(cx, "home-desk");
    drag_divider(cx, "divider-desk", 900., 0.);
    let narrowest = width_of(cx, "home-desk");
    double_click(cx, "divider-desk");
    let reset = width_of(cx, "home-desk");

    // Assert
    assert_eq!([wider, shown_again, narrowest, reset], [usual + 90., usual + 90., 260., usual]);
}

#[test]
fn the_first_inbox_item_and_the_aeon_on_home_are_as_high_as_a_drag_makes_them() {
    with_a_runtime_dir("divider_home_heights");
}

#[gpui::test]
fn divider_home_heights(cx: &mut gpui::TestAppContext) {
    if !running_alone("divider_home_heights") {
        return;
    }
    // Setup
    let (_view, _daemon, cx) = open_home(cx, two_queued(), vec![note_thread("n-1")]);
    let usual = once_drawn(cx, "home-first").size.height;

    // Execute
    let first = drag_divider(cx, "divider-first", 0., -120.);
    let higher = once_drawn(cx, "home-first").size.height;
    resize(cx, 800.);
    let aeon = drag_divider(cx, "divider-aeon", 0., 70.);

    // Assert
    // A drag gives a whole number of px, and the item starts at half a one.
    assert!((f32::from(higher - usual) - 120.).abs() <= 0.5, "{usual} to {higher}");
    assert!((first.1 + 120.).abs() <= 0.5, "{first:?}");
    assert_eq!(aeon, (0., 70.));
}

#[test]
fn the_list_of_the_inbox_is_resized_beside_the_item_and_under_it() {
    with_a_runtime_dir("divider_inbox");
}

#[gpui::test]
fn divider_inbox(cx: &mut gpui::TestAppContext) {
    if !running_alone("divider_inbox") {
        return;
    }
    // Setup
    let _daemon = inbox_daemon(vec![note_thread("n-1"), note_thread("n-2")]);
    let (_view, cx) = open_inbox_page(cx, "Inbox");
    let usual = width_of(cx, "inbox-list");

    // Execute
    drag_divider(cx, "divider-list", 60., 0.);
    let narrower = width_of(cx, "inbox-list");
    resize(cx, 1000.);
    let under = drag_divider(cx, "divider-low-list", 0., -50.);

    // Assert
    assert_eq!(narrower, usual - 60.);
    assert_eq!(under, (0., -50.));
}

#[test]
fn the_history_of_an_issue_is_resized() {
    with_a_runtime_dir("divider_item");
}

#[gpui::test]
fn divider_item(cx: &mut gpui::TestAppContext) {
    if !running_alone("divider_item") {
        return;
    }
    // Setup
    let (_view, _daemon, cx) = open_item(cx, work_item(528, Step::Implementation), Vec::new());

    // Execute
    let history = drag_divider(cx, "divider-history", -40., 0.);

    // Assert
    assert_eq!(history, (-40., 0.));
}

#[test]
fn the_sections_of_config_are_resized() {
    with_a_config_page("divider_config");
}

#[gpui::test]
fn divider_config(cx: &mut gpui::TestAppContext) {
    if !running_alone("divider_config") {
        return;
    }
    // Setup
    let page = ConfigPage::open(cx, "app");

    // Execute
    let sections = drag_divider(page.cx, "divider-nav", 45., 0.);

    // Assert
    assert_eq!(sections, (45., 0.));
}

#[test]
fn the_list_and_the_activity_of_archons_are_resized() {
    with_an_archons_page("divider_archons");
}

#[gpui::test]
fn divider_archons(cx: &mut gpui::TestAppContext) {
    if !running_alone("divider_archons") {
        return;
    }
    // Setup
    let mut page = open_archons(cx);
    page.press("archon-acme__app__docs");
    resize(page.cx, 1900.);

    // Execute
    let list = drag_divider(page.cx, "divider-list", 45., 0.);
    let activity = drag_divider(page.cx, "divider-activity", -45., 0.);
    let (border, column) = (once_drawn(page.cx, "divider-activity"), once_drawn(page.cx, "archon-activity"));

    // Assert
    assert_eq!((list, activity), ((45., 0.), (-45., 0.)));
    assert_eq!(border.center().x, column.left());
}

#[test]
fn the_editor_of_metrics_is_resized_beside_the_charts_and_under_them() {
    with_a_runtime_dir("divider_metrics");
}

#[gpui::test]
fn divider_metrics(cx: &mut gpui::TestAppContext) {
    if !running_alone("divider_metrics") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    page.press_nth("edit-chart-", 0);
    once_drawn(page.cx, "metrics-editor");

    // Execute
    let beside = drag_divider(page.cx, "divider-editor", -55., 0.);
    resize(page.cx, 1200.);
    let under = drag_divider(page.cx, "divider-low-editor", 0., 65.);

    // Assert
    assert_eq!((beside, under), ((-55., 0.), (0., 65.)));
}
