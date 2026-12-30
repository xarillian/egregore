#[test]
fn the_interface_starts_in_its_folders_space_and_beside_a_running_aeon() {
    in_own_process("interface_placement");
}

#[gpui::test]
fn interface_placement(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("interface_placement") {
        return;
    }
    let layout = json!({ "id": "main", "type": "block", "content": { "mod": "interface-probe" } });
    let (view, cx) = open_window(cx, "interface-probe", "export default () => null;", layout);
    let mut started = 0;
    let core = crate::hc::answering(move |method, params| {
        assert_eq!((method, &params["argv"]), ("terminal.run", &json!(["egregore", "--config", "c.toml"])));
        started += 1;
        json!({ "address": format!("t{started}") })
    });
    let start = |beside: Option<&str>, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |this, window, _| {
            let argv = ["egregore", "--config", "c.toml"].map(String::from).into();
            this.start_interface(argv, "/work".into(), beside, super::TabSelection::Select, window).unwrap();
            let terminals = |tab: &crate::model::Tab| -> Vec<String> {
                tab.root.terminals().iter().filter_map(|n| n.terminal()).map(str::to_owned).collect()
            };
            let spaces: Vec<_> =
                this.model.spaces.iter().map(|s| s.tabs.iter().map(terminals).collect::<Vec<_>>()).collect();
            let focused = this.model.focused_pane().and_then(|pane| this.model.address_of(&pane));
            (spaces, focused.unwrap())
        })
    };
    accept_layout_changes(&view, core, cx);

    let in_a_new_space = start(None, cx);
    let in_the_folders_space = start(None, cx);
    let beside_the_first = start(Some("t1"), cx);
    let beside_no_pane = start(Some("t99"), cx);

    let tabs = |tabs: &[&[&str]]| vec![tabs.iter().map(|t| t.iter().map(|t| t.to_string()).collect()).collect::<Vec<Vec<_>>>()];
    assert_eq!(in_a_new_space, (tabs(&[&["t1"]]), "t1".into()));
    assert_eq!(in_the_folders_space, (tabs(&[&["t1"], &["t2"]]), "t2".into()));
    assert_eq!(beside_the_first, (tabs(&[&["t3", "t1"], &["t2"]]), "t3".into()));
    assert_eq!(beside_no_pane, (tabs(&[&["t3", "t1"], &["t4"], &["t2"]]), "t4".into()));
}

/// Connects the window to `core` as if it had served the layout, which the offline core of a test refuses.
fn accept_layout_changes(
    view: &gpui::Entity<super::AppWindow>,
    core: std::sync::Arc<crate::hc::Core>,
    cx: &mut gpui::VisualTestContext,
) {
    view.update(cx, |this, _| {
        this.core = core;
        let mut local = crate::mirror_sync::Slot::default();
        local.connection(true, None, None);
        local.available = true;
        this.documents.insert(String::new(), local);
    });
}

const EMPTY_MOD: &str = "export default () => null;";

fn empty_layout() -> serde_json::Value {
    serde_json::json!({ "id": "main", "type": "block", "content": { "mod": "start-probe" } })
}

/// Returns a core that starts the terminals `t1`, `t2`, and so on, and accepts every other call.
fn starting_core() -> std::sync::Arc<crate::hc::Core> {
    let mut started = 0;
    crate::hc::answering(move |method, _| {
        if method != "terminal.run" {
            return serde_json::json!({});
        }
        started += 1;
        serde_json::json!({ "address": format!("t{started}") })
    })
}

/// Hands the window the layout document of this computer, as herdr-core serves it.
fn serve_layout(
    view: &gpui::Entity<super::AppWindow>,
    document: &crate::mirror::Document,
    version: u64,
    cx: &mut gpui::VisualTestContext,
) {
    let read = crate::mirror_sync::Outcome::Read(document.clone(), version);
    view.update_in(cx, |this, window, cx| {
        this.documents.entry(String::new()).or_default().connection(true, None, None);
        this.documents_updated(None, vec![(String::new(), read)], window, cx);
    });
}

/// Starts the window as a new process does: without a layout until herdr-core serves `document`.
fn start_again(
    view: &gpui::Entity<super::AppWindow>,
    document: &crate::mirror::Document,
    cx: &mut gpui::VisualTestContext,
) {
    view.update(cx, |this, _| {
        this.model = crate::model::Model::default();
        this.documents.clear();
    });
    serve_layout(view, document, 1, cx);
}

/// Returns the shown tab's name, and the name of every tab.
fn shown_and_all_tabs(
    view: &gpui::Entity<super::AppWindow>,
    cx: &mut gpui::VisualTestContext,
) -> (String, Vec<String>) {
    view.update(cx, |this, _| {
        let shown = this.model.active_tab().map(|tab| tab.name.clone()).unwrap_or_default();
        (shown, this.model.tabs().map(|tab| tab.name.clone()).collect())
    })
}

/// Returns a layout of one space with the tabs `work` and `notes`.
fn two_saved_tabs() -> crate::mirror::Document {
    let mut model = crate::model::Model::default();
    model.add_space("space", "", "/work", crate::model::Tab::new("tab-work", "work", "p-work", "t-work"));
    model.add_tab("space", crate::model::Tab::new("tab-notes", "notes", "p-notes", "t-notes"));
    crate::mirror::Document::capture(&model, None)
}

#[test]
fn each_start_shows_home_in_front_of_the_restored_tabs_and_a_later_read_leaves_the_chosen_tab() {
    in_own_process("start_on_home");
}

#[gpui::test]
fn start_on_home(cx: &mut gpui::TestAppContext) {
    if !running_alone("start_on_home") {
        return;
    }
    // Setup
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());
    let saved = two_saved_tabs();

    // Execute
    serve_layout(&view, &saved, 1, cx);
    let started = shown_and_all_tabs(&view, cx);
    let with_home = view.update(cx, |this, _| {
        this.model.select_tab("tab-work");
        crate::mirror::Document::capture(&this.model, None)
    });
    serve_layout(&view, &with_home, 2, cx);
    let after_a_reconnect = shown_and_all_tabs(&view, cx);
    start_again(&view, &with_home, cx);
    let started_again = shown_and_all_tabs(&view, cx);

    // Assert
    let all = ["work", "notes", "Home"].map(String::from).to_vec();
    let sorted = |(shown, mut tabs): (String, Vec<String>)| {
        tabs.sort_by_key(|tab| all.iter().position(|name| name == tab));
        (shown, tabs)
    };
    assert_eq!(sorted(started), ("Home".into(), all.clone()));
    assert_eq!(sorted(after_a_reconnect), ("work".into(), all.clone()));
    assert_eq!(sorted(started_again), ("Home".into(), all.clone()), "the second start uses the tab of the first");
}

#[test]
fn a_machine_that_connects_after_the_start_does_not_take_the_window_off_home() {
    in_own_process("start_before_a_machine");
}

#[gpui::test]
fn start_before_a_machine(cx: &mut gpui::TestAppContext) {
    if !running_alone("start_before_a_machine") {
        return;
    }
    // Setup
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());
    let last = serde_json::json!({
        "active": "box/space", "spaces": { "box/space": "box/tab-notes" }, "tabs": {}, "recent": [], "attention": {},
    });
    view.update(cx, |this, _| {
        this.initial_view = Some(serde_json::from_value(last).unwrap());
        this.documents.entry("box".into()).or_default().connection(true, None, None);
    });
    serve_layout(&view, &two_saved_tabs(), 1, cx);

    // Execute
    let read = crate::mirror_sync::Outcome::Read(two_saved_tabs(), 1);
    view.update_in(cx, |this, window, cx| {
        this.documents_updated(None, vec![("box".into(), read)], window, cx);
    });

    // Assert
    assert_eq!(shown_and_all_tabs(&view, cx).0, "Home");
    let chosen_there = view.update(cx, |this, _| this.model.space("box/space").unwrap().active.clone());
    assert_eq!(chosen_there.as_deref(), Some("box/tab-notes"), "the space keeps its own last tab");
}

#[test]
fn a_first_start_without_a_space_makes_one_for_home() {
    in_own_process("start_without_a_space");
}

#[gpui::test]
fn start_without_a_space(cx: &mut gpui::TestAppContext) {
    if !running_alone("start_without_a_space") {
        return;
    }
    // Setup
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());
    let empty = crate::mirror::Document::capture(&crate::model::Model::default(), None);

    // Execute
    serve_layout(&view, &empty, 1, cx);

    // Assert
    assert_eq!(shown_and_all_tabs(&view, cx), ("Home".into(), vec!["Home".into()]));
}

#[test]
fn a_window_without_a_home_page_starts_on_its_last_tab() {
    in_own_process("start_without_home");
}

#[gpui::test]
fn start_without_home(cx: &mut gpui::TestAppContext) {
    if !running_alone("start_without_home") {
        return;
    }
    // Setup
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());
    let last = serde_json::json!({
        "active": "space", "spaces": { "space": "tab-notes" }, "tabs": {}, "recent": [], "attention": {},
    });
    view.update(cx, |this, _| {
        this.folders.remove("home").expect("the shipped page");
        this.initial_view = Some(serde_json::from_value(last).unwrap());
    });

    // Execute
    serve_layout(&view, &two_saved_tabs(), 1, cx);

    // Assert
    assert_eq!(shown_and_all_tabs(&view, cx), ("notes".into(), vec!["work".into(), "notes".into()]));
}

#[test]
fn a_page_of_the_operator_named_home_is_the_one_a_start_shows() {
    in_own_process("start_on_own_home");
}

#[gpui::test]
fn start_on_own_home(cx: &mut gpui::TestAppContext) {
    if !running_alone("start_on_own_home") {
        return;
    }
    // Setup
    let folder = crate::mods::app_dir().join("mods/my-home");
    std::fs::create_dir_all(&folder).unwrap();
    let page = r#"{"place":"none","page":{"name":"Home","icon":"mods/home/home.svg"}}"#;
    std::fs::write(folder.join("mod.json"), page).unwrap();
    std::fs::write(folder.join("main.js"), EMPTY_MOD).unwrap();
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());

    // Execute
    serve_layout(&view, &two_saved_tabs(), 1, cx);

    // Assert
    let shown = view.update(cx, |this, _| match this.model.active_tab().unwrap().root.panes()[0].content() {
        Some(crate::layout::Content::Mod { name, .. }) => name.clone(),
        other => format!("{other:?}"),
    });
    assert_eq!(shown, "my-home");
}

#[test]
fn the_calls_of_a_start_leave_home_shown_and_put_the_interface_and_the_aeon_in_one_tab_behind_it() {
    in_own_process("start_behind_home");
}

/// Runs a window command as `egregore-ui do` does, and returns the name of the tab that is then shown.
fn shown_after(
    view: &gpui::Entity<super::AppWindow>,
    name: &str,
    args: serde_json::Value,
    cx: &mut gpui::VisualTestContext,
) -> String {
    let reply = view.update_in(cx, |this, window, cx| this.run_as(name, args, false, window, cx));
    assert!(reply.get("error").is_none(), "{name}: {reply}");
    cx.run_until_parked();
    shown_and_all_tabs(view, cx).0
}

/// Returns the terminals of the tab that shows `address`, and the terminal of its focused pane.
fn tab_showing(
    view: &gpui::Entity<super::AppWindow>,
    address: &str,
    cx: &mut gpui::VisualTestContext,
) -> (Vec<String>, String) {
    view.update(cx, |this, _| {
        let tab = this.model.tab_of(&this.model.pane_of(address).unwrap()).unwrap();
        let terminals = tab.root.terminals().iter().filter_map(|n| n.terminal()).map(str::to_owned).collect();
        (terminals, this.model.address_of(&tab.focused_pane().unwrap()).unwrap())
    })
}

#[gpui::test]
fn start_behind_home(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("start_behind_home") {
        return;
    }
    // Setup
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());
    accept_layout_changes(&view, starting_core(), cx);
    // The first start has a space for the folder, and the second has none.
    for (folder, interface) in [("/work", "t1"), ("/elsewhere", "t2")] {
        let aeon = format!("aeon-of-{interface}");
        start_again(&view, &two_saved_tabs(), cx);
        view.update(cx, |this, _| this.live.insert(aeon.clone(), json!({ "address": aeon })));

        // Execute
        let start = json!({ "argv": ["egregore"], "folder": folder, "beside": null, "focus": false });
        let started = shown_after(&view, "interface.start", start, cx);
        let keep = json!({ "terminal": aeon, "beside": interface });
        shown_after(&view, "terminal.keep", keep, cx);
        once(cx, "the aeon's pane", |cx| view.update(cx, |this, _| this.model.pane_of(&aeon)));
        let kept = shown_and_all_tabs(&view, cx).0;
        let beside = tab_showing(&view, interface, cx);
        let focus = json!({ "terminal": interface, "select": false });
        let focused = shown_after(&view, "pane.focus", focus, cx);

        // Assert
        assert_eq!([started, kept, focused], ["Home"; 3], "{folder}");
        let both = vec![interface.to_owned(), aeon.clone()];
        assert_eq!(beside, (both.clone(), aeon), "{folder}");
        assert_eq!(tab_showing(&view, interface, cx), (both, interface.to_owned()), "{folder}");
    }
}

#[test]
fn an_interface_started_beside_a_running_aeon_is_shown_unless_focus_is_false() {
    in_own_process("start_beside_an_aeon");
}

#[gpui::test]
fn start_beside_an_aeon(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("start_beside_an_aeon") {
        return;
    }
    // Setup
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());
    accept_layout_changes(&view, starting_core(), cx);
    for (focus, interface, shown) in [(json!(false), "t1", "Home"), (json!(null), "t2", "work")] {
        start_again(&view, &two_saved_tabs(), cx);

        // Execute
        let start = json!({ "argv": ["egregore"], "folder": "/work", "beside": "t-work", "focus": focus });
        let started = shown_after(&view, "interface.start", start, cx);

        // Assert
        assert_eq!(started, shown);
        let left_of_the_aeon = vec![interface.to_owned(), "t-work".to_owned()];
        assert_eq!(tab_showing(&view, interface, cx), (left_of_the_aeon, interface.to_owned()));
    }
}

#[test]
fn a_command_that_cannot_place_a_terminal_beside_another_says_why() {
    in_own_process("beside_refusals");
}

#[gpui::test]
fn beside_refusals(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("beside_refusals") {
        return;
    }
    // Setup
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());
    accept_layout_changes(&view, starting_core(), cx);
    start_again(&view, &two_saved_tabs(), cx);
    view.update(cx, |this, _| this.live.insert("t-aeon".into(), json!({ "address": "t-aeon" })));

    // Execute
    let mut refused = |name: &str, args: serde_json::Value| {
        let reply = view.update_in(cx, |this, window, cx| this.run_as(name, args, false, window, cx));
        reply["error"].as_str().unwrap_or_default().to_owned()
    };
    let no_pane = refused("terminal.keep", json!({ "terminal": "t-aeon", "beside": "t-gone" }));
    let in_a_tab = refused("terminal.keep", json!({ "terminal": "t-aeon", "beside": "t-work", "place": "tab" }));
    let not_a_boolean = refused("pane.focus", json!({ "terminal": "t-work", "select": "no" }));

    // Assert
    assert_eq!(no_pane, "no pane shows terminal \"t-gone\"");
    assert_eq!(in_a_tab, "terminal.keep place beside a terminal is right or down, not \"tab\"");
    assert_eq!(not_a_boolean, "pane.focus select is true or false");
}

#[test]
fn the_close_button_closes_the_window() {
    in_own_process("close_button");
}

#[gpui::test]
fn close_button(cx: &mut gpui::TestAppContext) {
    if !running_alone("close_button") {
        return;
    }
    let layout = serde_json::json!({ "id": "main", "type": "block", "content": { "mod": "close-probe" } });
    let (_view, cx) = open_window(cx, "close-probe", "export default () => null;", layout);

    let closes = cx.simulate_close();

    assert!(closes, "a window that only hides would keep egregore's daemon running");
}
