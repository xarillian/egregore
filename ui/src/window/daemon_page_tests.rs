/// Lists `terminals` as the live ones, each as an address and its `egregore.role`.
fn list_roles(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext, terminals: &[(&str, &str)]) {
    let listed: Vec<_> = terminals
        .iter()
        .map(|(address, role)| serde_json::json!({ "address": address, "state": "live", "labels": { "egregore.role": role } }))
        .collect();
    view.update_in(cx, |this, window, cx| {
        this.terminals_listed(serde_json::json!({ "terminals": listed }), window, cx);
    });
}

#[test]
fn the_daemon_page_is_below_the_inbox() {
    with_a_runtime_dir("daemon_page_place");
}

#[gpui::test]
fn daemon_page_place(cx: &mut gpui::TestAppContext) {
    if !running_alone("daemon_page_place") {
        return;
    }
    // Setup and execute
    let (_view, cx) = open_inbox_window(cx);

    // Assert
    let names = once(cx, "the pages", |_| {
        let pages = crate::mods::shared("pages")?;
        let names: Vec<_> = pages.as_array()?.iter().filter_map(|page| page["name"].as_str().map(str::to_owned)).collect();
        (!names.is_empty()).then_some(names)
    });
    let inbox = names.iter().position(|name| name == "Inbox").expect("the Inbox page");
    assert_eq!(names.get(inbox + 1).map(String::as_str), Some("Daemon"), "{names:?}");
}

#[test]
fn the_daemon_page_shows_the_terminal_of_the_daemon_from_its_start_to_its_end() {
    with_a_runtime_dir("daemon_page_terminal");
}

#[gpui::test]
fn daemon_page_terminal(cx: &mut gpui::TestAppContext) {
    if !running_alone("daemon_page_terminal") {
        return;
    }
    // Setup
    let (view, cx) = open_inbox_page(cx, "Daemon");
    once_drawn(cx, "daemon-none");

    // Execute and assert: a daemon on another machine and the aeon are not this computer's daemon.
    list_roles(&view, cx, &[("t1", "aeon"), ("server/t2", "daemon"), ("t3", "daemon")]);
    once_gone(cx, "daemon-none");
    let shown = once(cx, "the terminal of the daemon", |cx| page_terminals(&view, cx, "daemon").pop());
    assert_eq!(shown.0, "t3");
    list_roles(&view, cx, &[("t1", "aeon")]);
    once_drawn(cx, "daemon-none");
}
