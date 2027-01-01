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
fn each_start_shows_home_in_place_of_the_restored_tabs_and_a_later_read_leaves_the_chosen_tab() {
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
    view.update(cx, |this, _| this.model.select_tab("tab-work"));
    serve_layout(&view, &saved, 2, cx);
    let after_a_reconnect = shown_and_all_tabs(&view, cx);
    start_again(&view, &saved, cx);
    let started_again = shown_and_all_tabs(&view, cx);

    // Assert
    let all = ["work", "notes", "Home"].map(String::from).to_vec();
    assert_eq!(started, ("Home".into(), all.clone()));
    assert_eq!(after_a_reconnect, ("work".into(), all.clone()));
    assert_eq!(started_again, ("Home".into(), all));
}

#[test]
fn a_start_removes_the_page_tabs_of_an_older_layout_and_keeps_the_space_that_held_them() {
    in_own_process("start_with_page_tabs");
}

#[gpui::test]
fn start_with_page_tabs(cx: &mut gpui::TestAppContext) {
    use crate::{layout::{Content, Node}, model::{Model, Tab}};
    if !running_alone("start_with_page_tabs") {
        return;
    }
    // Setup
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());
    let mod_tab = |id: &str| {
        let content = Content::Mod { name: id.into(), props: serde_json::Value::Null };
        Tab::with_pane(&format!("tab-{id}"), id, Node::block(format!("p-{id}"), content))
    };
    let mut saved = Model::default();
    saved.add_space("pages", "", "/home", mod_tab("inbox"));
    saved.add_tab("pages", mod_tab("metrics"));
    saved.add_space("work", "", "/work", mod_tab("start-probe"));
    saved.add_tab("work", mod_tab("home"));

    // Execute
    serve_layout(&view, &crate::mirror::Document::capture(&saved, None), 1, cx);

    // Assert
    let left: Vec<_> = view.update(cx, |this, _| {
        this.model.spaces.iter().map(|space| (space.id.clone(), space.tabs.iter().map(|tab| tab.name.clone()).collect::<Vec<_>>())).collect()
    });
    assert_eq!(left, [("pages".to_owned(), vec![]), ("work".to_owned(), vec!["start-probe".to_owned()])]);
    assert_eq!(shown_and_all_tabs(&view, cx).0, "Home");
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
fn a_first_start_shows_home_without_a_space() {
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
fn the_daemon_runs_once_in_a_terminal_that_no_pane_shows_and_replaces_one_that_ended() {
    in_own_process("start_daemon_unseen");
}

#[gpui::test]
fn start_daemon_unseen(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("start_daemon_unseen") {
        return;
    }
    // Setup
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let core = crate::hc::answering({
        let calls = calls.clone();
        move |method, params| {
            calls.lock().unwrap().push((method.to_owned(), params.clone()));
            json!({ "address": "t-daemon" })
        }
    });
    accept_layout_changes(&view, core, cx);
    start_again(&view, &two_saved_tabs(), cx);
    let daemon = |state: &str| json!({ "state": state, "labels": { "egregore.role": "daemon", "egregore.agents-space": "space" } });
    view.update(cx, |this, _| this.live.insert("t-ended".into(), daemon("ended")));
    let start = |cx: &mut gpui::VisualTestContext| {
        let args = json!({ "argv": ["egregore", "daemon", "serve"], "folder": "/elsewhere" });
        view.update_in(cx, |this, window, cx| this.run_as("daemon.start", args, false, window, cx))
    };
    calls.lock().unwrap().clear();

    // Execute
    let started = start(cx);
    let made = std::mem::take(&mut *calls.lock().unwrap());
    view.update_in(cx, |this, window, cx| {
        this.live.remove("t-ended");
        this.live.insert("t-daemon".into(), daemon("live"));
        this.reconcile(window, cx);
    });
    let again = start(cx);
    cx.run_until_parked();

    // Assert
    assert_eq!(started["terminal"], "t-daemon", "{started}");
    assert_eq!(again["terminal"], "t-daemon", "{again}");
    let [(run, params), (kill, ended)] = &made[..] else { panic!("{made:?}") };
    assert_eq!((run.as_str(), &params["argv"]), ("terminal.run", &json!(["egregore", "daemon", "serve"])));
    assert_eq!(params["labels"], json!({ "egregore.role": "daemon", "egregore.agents-space": "space" }));
    assert_eq!((kill.as_str(), &ended["terminal"]), ("terminal.kill", &json!("t-ended")));
    assert!(!calls.lock().unwrap().iter().any(|(method, _)| method == "terminal.run"), "the second start runs nothing");
    let pane = view.update(cx, |this, _| this.model.pane_of("t-daemon"));
    assert_eq!((pane, shown_and_all_tabs(&view, cx).0), (None, "Home".to_owned()));
}

#[test]
fn a_daemon_started_before_any_space_exists_gets_one_for_its_folder() {
    in_own_process("start_daemon_first");
}

#[gpui::test]
fn start_daemon_first(cx: &mut gpui::TestAppContext) {
    if !running_alone("start_daemon_first") {
        return;
    }
    // Setup
    let (view, cx) = open_window(cx, "start-probe", EMPTY_MOD, empty_layout());
    accept_layout_changes(&view, starting_core(), cx);
    let args = serde_json::json!({ "argv": ["egregore", "daemon", "serve"], "folder": "/work" });

    // Execute
    let started = view.update_in(cx, |this, window, cx| this.run_as("daemon.start", args, false, window, cx));

    // Assert
    assert_eq!(started["terminal"], "t1", "{started}");
    let spaces = view.update(cx, |this, _| {
        this.model.spaces.iter().map(|space| (space.folder.clone(), space.tabs.len())).collect::<Vec<_>>()
    });
    assert_eq!(spaces, [("/work".to_owned(), 0)]);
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
