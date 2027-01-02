/// The window with `tabs` in the shown space, each with one pane named after it and a terminal `t-<tab>`.
fn open_tabs<'a>(
    cx: &'a mut gpui::TestAppContext,
    tabs: &[&str],
) -> (gpui::Entity<super::AppWindow>, &'a mut gpui::VisualTestContext) {
    let layout = serde_json::json!({ "id": "context", "type": "block", "content": { "tab": "active" } });
    let (view, cx) = open_window(cx, "viewer", "export default () => null;", layout);
    let tab = |name: &&str| super::Tab::new(name, "", &format!("p-{name}"), &format!("t-{name}"));
    view.update_in(cx, |this, window, cx| {
        this.model.add_space("space", "test", "/", tab(&tabs[0]));
        for name in &tabs[1..] {
            this.model.add_tab_unselected("space", tab(name));
        }
        this.documents.entry(String::new()).or_default().available = true;
        this.sync(window, cx);
    });
    (view, cx)
}

/// Runs a command as a script does, and returns its reply.
fn script(
    view: &gpui::Entity<super::AppWindow>,
    cx: &mut gpui::VisualTestContext,
    command: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    view.update_in(cx, |this, window, cx| this.run_as(command, args, false, window, cx))
}

/// Runs a command that must fail, and returns why it did.
#[track_caller]
fn refusal(
    view: &gpui::Entity<super::AppWindow>,
    cx: &mut gpui::VisualTestContext,
    command: &str,
    args: serde_json::Value,
) -> String {
    let reply = script(view, cx, command, args);
    reply["error"].as_str().unwrap_or_else(|| panic!("{command} ran: {reply}")).to_owned()
}

fn active_tab(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext) -> String {
    view.update(cx, |this, _| this.model.active_tab().unwrap().id.clone())
}

fn open_overlays(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext) -> Vec<String> {
    view.update(cx, |this, _| this.overlays.iter().map(|overlay| overlay.id.clone()).collect())
}

#[test]
fn tabs_are_stepped_through_picked_and_put_away() {
    in_own_process("tab_commands");
}

#[gpui::test]
fn tab_commands(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("tab_commands") {
        return;
    }
    let (view, cx) = open_tabs(cx, &["a", "b", "c"]);

    for (command, args, shown) in [
        ("tab.next", json!({}), "b"),
        ("tab.next", json!({}), "c"),
        ("tab.next", json!({}), "a"),
        ("tab.prev", json!({}), "c"),
        ("tab.prev", json!({}), "b"),
        ("tab.select", json!({ "index": 1 }), "a"),
        ("tab.select", json!({ "id": "c" }), "c"),
        ("tab.settle", json!({ "id": "b" }), "c"),
        ("tab.prev", json!({}), "a"),
        ("tab.next", json!({}), "c"),
        ("tab.select", json!({ "index": 2 }), "c"),
        ("tab.unsettle", json!({ "id": "b" }), "c"),
        ("tab.select", json!({ "index": 2 }), "b"),
    ] {
        let reply = script(&view, cx, command, args.clone());
        assert_eq!(reply, json!({ "ok": true }), "{command} {args}");
        assert_eq!(active_tab(&view, cx), shown, "after {command} {args}");
    }
    for (command, args) in [
        ("tab.select", json!({ "index": 0 })),
        ("tab.select", json!({ "index": 4 })),
        ("tab.select", json!({ "id": "nope" })),
        ("tab.settle", json!({ "id": "nope" })),
        ("tab.unsettle", json!({ "id": "nope" })),
        ("tab.rename", json!({ "id": "nope", "name": "x" })),
        ("tab.move", json!({ "id": "nope", "index": 0 })),
        ("tab.close", json!({ "id": "nope" })),
    ] {
        refusal(&view, cx, command, args);
        assert_eq!(active_tab(&view, cx), "b", "{command} changes nothing when it fails");
    }

    script(&view, cx, "tab.rename", json!({ "name": "  build  " }));
    script(&view, cx, "tab.close", json!({ "id": "a" }));
    view.update(cx, |this, _| {
        let tabs: Vec<_> = this.model.tabs().map(|tab| (tab.id.as_str(), tab.name.as_str())).collect();
        assert_eq!(tabs, [("b", "build"), ("c", "")]);
    });
}

#[test]
fn spaces_are_stepped_through_moved_renamed_and_closed_only_once_confirmed() {
    in_own_process("space_commands");
}

#[gpui::test]
fn space_commands(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("space_commands") {
        return;
    }
    let (view, cx) = open_tabs(cx, &["a"]);
    view.update_in(cx, |this, window, cx| {
        this.model.add_space_unshown("second", "", "/", super::Tab::new("b", "", "p-b", "t-b"));
        this.model.add_space_unshown("third", "", "/", super::Tab::new("c", "", "p-c", "t-c"));
        this.sync(window, cx);
    });
    let spaces = |cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, _| {
            let ids: Vec<String> = this.model.spaces.iter().map(|space| space.id.clone()).collect();
            (this.model.active.clone().unwrap(), ids.join(" "))
        })
    };

    for (command, args, active, order) in [
        ("space.next", json!({}), "second", "space second third"),
        ("space.next", json!({}), "third", "space second third"),
        ("space.next", json!({}), "space", "space second third"),
        ("space.prev", json!({}), "third", "space second third"),
        ("space.prev", json!({}), "second", "space second third"),
        ("space.select", json!({ "index": 1 }), "space", "space second third"),
        ("space.select", json!({ "id": "third" }), "third", "space second third"),
        ("space.move", json!({ "id": "third", "index": 0 }), "third", "third space second"),
        ("space.close", json!({ "confirmed": true }), "space", "space second"),
    ] {
        let reply = script(&view, cx, command, args.clone());
        assert_eq!(reply, json!({ "ok": true }), "{command} {args}");
        assert_eq!(spaces(cx), (active.to_owned(), order.to_owned()), "after {command} {args}");
    }
    for (command, args) in [
        ("space.select", json!({ "index": 0 })),
        ("space.select", json!({ "index": 9 })),
        ("space.select", json!({ "id": "nope" })),
        ("space.move", json!({ "id": "nope", "index": 0 })),
        ("space.rename", json!({ "id": "nope", "name": "x" })),
        ("space.close", json!({ "id": "nope", "confirmed": true })),
        ("space.close", json!({ "id": "space" })),
        ("space.close", json!({ "id": "space", "confirmed": false })),
    ] {
        refusal(&view, cx, command, args);
        assert_eq!(spaces(cx).1, "space second", "{command}");
    }

    script(&view, cx, "space.rename", json!({ "name": " work " }));
    assert_eq!(view.update(cx, |this, _| this.model.active_space().unwrap().name.clone()), "work");
    // A person is asked instead of refused.
    view.update_in(cx, |this, window, cx| this.run("space.close", json!({}), window, cx));
    assert_eq!((spaces(cx).1.as_str(), open_overlays(&view, cx).len()), ("space second", 1));
}

#[test]
fn a_space_outlives_its_last_tab_and_then_closes_without_asking() {
    in_own_process("space_without_tabs");
}

#[gpui::test]
fn space_without_tabs(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("space_without_tabs") {
        return;
    }
    // Setup
    let (view, cx) = open_tabs(cx, &["a"]);
    let spaces = |cx: &mut gpui::VisualTestContext| view.update(cx, |this, _| this.model.spaces.len());

    // Execute
    script(&view, cx, "tab.close", json!({ "id": "a" }));
    let (kept, selected) = (spaces(cx), script(&view, cx, "space.select", json!({ "index": 1 })));
    script(&view, cx, "space.close", json!({ "id": "space" }));

    // Assert
    assert_eq!((kept, selected), (1, json!({ "ok": true })));
    assert_eq!(spaces(cx), 0);
}

#[test]
fn panes_are_split_zoomed_focused_and_closed() {
    in_own_process("pane_commands");
}

#[gpui::test]
fn pane_commands(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("pane_commands") {
        return;
    }
    let (view, cx) = open_tabs(cx, &["a", "b"]);
    let panes = |cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, _| {
            let tab = this.model.active_tab().unwrap();
            (tab.root.visible_blocks().len(), this.model.focused_pane().unwrap(), tab.zoomed.clone())
        })
    };

    // Splits
    let props = json!({ "file": "a.txt" });
    let args = json!({ "direction": "right", "mod": "viewer", "props": props });
    let right = script(&view, cx, "pane.split", args)["pane"].as_str().unwrap().to_owned();
    let args = json!({ "direction": "down", "pane": "p-a", "mod": "viewer" });
    let below = script(&view, cx, "pane.split", args)["pane"].as_str().unwrap().to_owned();
    view.update(cx, |this, _| {
        let root = &this.model.active_tab().unwrap().root;
        assert_eq!(root.axis(), Some(super::Axis::Row));
        assert_eq!(root.children()[0].axis(), Some(super::Axis::Column));
        assert_eq!(root.children()[1].id, right);
        assert!(root.children()[0].find(&below).is_some());
        let Some(super::Content::Mod { name, props: given }) = root.children()[1].content() else { panic!("a mod") };
        assert_eq!((name.as_str(), given), ("viewer", &props));
    });
    for args in [
        json!({ "direction": "left", "mod": "viewer" }),
        json!({ "direction": "right", "mod": "missing" }),
        json!({ "direction": "right", "mod": "viewer", "pane": "nope" }),
    ] {
        refusal(&view, cx, "pane.split", args);
    }
    assert_eq!(panes(cx).0, 3);

    // Zoom and focus
    script(&view, cx, "pane.focus", json!({ "pane": "p-a" }));
    script(&view, cx, "pane.zoom", json!({}));
    assert_eq!(panes(cx), (3, "p-a".into(), Some("p-a".into())));
    script(&view, cx, "pane.zoom", json!({}));
    assert_eq!(panes(cx).2, None);
    script(&view, cx, "pane.focus", json!({ "terminal": "t-b" }));
    assert_eq!((active_tab(&view, cx), panes(cx).1), ("b".into(), "p-b".into()));
    refusal(&view, cx, "pane.focus", json!({ "terminal": "nope" }));
    refusal(&view, cx, "pane.go", json!({ "direction": "sideways" }));

    // Close
    script(&view, cx, "tab.select", json!({ "id": "a" }));
    script(&view, cx, "pane.close", json!({ "pane": right }));
    assert_eq!(panes(cx).0, 2);
    refusal(&view, cx, "pane.close", json!({ "pane": "nope" }));
    script(&view, cx, "pane.close", json!({ "pane": below }));
    script(&view, cx, "pane.close", json!({ "pane": "p-a" }));
    assert_eq!(active_tab(&view, cx), "b", "the last pane takes its tab along");
}

#[test]
fn focusing_the_terminal_of_a_block_gives_it_the_keyboard_unless_a_dialog_is_open() {
    in_own_process("block_terminal_focus");
}

#[gpui::test]
fn block_terminal_focus(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("block_terminal_focus") {
        return;
    }
    // Setup
    let layout = json!({ "id": "root", "type": "row", "children": [
        { "id": "tab", "type": "block", "content": { "tab": "active" } },
        { "id": "shell", "type": "block", "content": { "terminal": "t9" } }
    ] });
    let (view, cx) = open_window(cx, "notes", "export default () => null;", layout);
    let shell_gets_keys = |cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |this, window, cx| this.focus.clone().focus(window, cx));
        script(&view, cx, "pane.focus", json!({ "terminal": "t9" }));
        view.update_in(cx, |this, window, _| this.terms["shell"].focus.is_focused(window))
    };

    // Execute
    let alone = shell_gets_keys(cx);
    let dialog = json!({ "kind": "dialog", "mod": "notes" });
    view.update_in(cx, |this, window, cx| this.open_overlay("dialog".into(), dialog, window, cx));
    let behind_a_dialog = shell_gets_keys(cx);

    // Assert
    assert_eq!((alone, behind_a_dialog), (true, false));
}

#[test]
fn a_new_tab_can_show_a_mod_without_taking_the_focus() {
    in_own_process("mod_tab_command");
}

#[gpui::test]
fn mod_tab_command(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_tab_command") {
        return;
    }
    let (view, cx) = open_tabs(cx, &["a"]);

    let behind = script(&view, cx, "tab.new", json!({ "mod": "viewer", "name": " notes ", "focus": false }));
    assert_eq!((behind["space"].as_str(), active_tab(&view, cx)), (Some("space"), "a".into()));
    let shown = script(&view, cx, "tab.new", json!({ "mod": "viewer" }));
    assert_eq!(active_tab(&view, cx), shown["tab"].as_str().unwrap());
    view.update(cx, |this, _| assert_eq!(this.model.tab(behind["tab"].as_str().unwrap()).unwrap().name, "notes"));

    for args in [
        json!({ "mod": "missing" }),
        json!({ "mod": "viewer", "space": "nope" }),
        json!({ "mod": "viewer", "focus": "yes" }),
    ] {
        refusal(&view, cx, "tab.new", args);
    }
    assert_eq!(view.update(cx, |this, _| this.model.tabs().count()), 3);
}

#[test]
fn a_hidden_terminal_is_shown_in_a_pane_without_moving_there() {
    in_own_process("terminal_show_command");
}

#[gpui::test]
fn terminal_show_command(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("terminal_show_command") {
        return;
    }
    let (view, cx) = open_tabs(cx, &["a", "b"]);
    view.update(cx, |this, _| {
        for terminal in ["t-a", "t-b", "hidden"] {
            this.live.insert(terminal.into(), serde_json::from_value(json!({ "address": terminal })).unwrap());
        }
    });
    let swapped = |cx: &mut gpui::VisualTestContext| view.update(cx, |this, _| this.swapped.get("p-a").cloned());

    script(&view, cx, "terminal.show", json!({ "terminal": "hidden" }));
    assert_eq!(swapped(cx).as_deref(), Some("hidden"));
    script(&view, cx, "terminal.show", json!({ "terminal": "gone" }));
    assert_eq!(swapped(cx), None, "a terminal that ended gives the pane back");
    script(&view, cx, "terminal.show", json!({ "terminal": "hidden" }));
    script(&view, cx, "terminal.show", json!({ "terminal": "t-b" }));
    assert_eq!((swapped(cx), active_tab(&view, cx)), (None, "b".into()), "one with a pane is shown there");

    for (command, args) in [
        ("terminal.pin", json!({ "terminal": "gone", "pinned": true })),
        ("terminal.kill", json!({ "terminal": "gone" })),
        ("terminal.peek", json!({ "terminal": "gone" })),
        ("terminal.right_click", json!({ "terminal": "gone", "to": "menu" })),
        ("terminal.right_click", json!({ "terminal": "hidden", "to": "nowhere" })),
        ("agent.focus", json!({ "terminal": "gone" })),
        ("agent.select", json!({ "index": 0 })),
        ("agent.select", json!({ "index": 9 })),
    ] {
        refusal(&view, cx, command, args);
    }
}

#[test]
fn dialogs_of_the_app_open_once_and_close_on_a_second_press() {
    in_own_process("dialog_commands");
}

#[gpui::test]
fn dialog_commands(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("dialog_commands") {
        return;
    }
    let (view, cx) = open_tabs(cx, &["a"]);

    for (command, args, id) in [
        ("app.palette", json!({}), "palette"),
        ("app.help", json!({}), "help"),
        ("mod.open", json!({ "name": "viewer" }), "mod-viewer"),
    ] {
        script(&view, cx, command, args.clone());
        assert_eq!(open_overlays(&view, cx), [id], "{command}");
        script(&view, cx, command, args);
        assert_eq!(open_overlays(&view, cx), Vec::<String>::new(), "{command} again");
    }
    refusal(&view, cx, "mod.open", json!({ "name": "missing" }));

    // Settings stay open, and move to the section that was asked for.
    for args in [json!({}), json!({}), json!({ "section": "keys" })] {
        script(&view, cx, "app.settings", args);
        assert_eq!(open_overlays(&view, cx), ["settings"]);
    }
    script(&view, cx, "app.help", json!({}));
    script(&view, cx, "overlay.close", json!({}));
    assert_eq!(open_overlays(&view, cx), ["settings"], "the topmost closes first");
    script(&view, cx, "overlay.close", json!({ "id": "settings" }));
    assert_eq!(open_overlays(&view, cx), Vec::<String>::new());
}

#[test]
fn layout_commands_hide_resize_and_replace_nodes_and_save_the_result() {
    in_own_process("layout_commands");
}

#[gpui::test]
fn layout_commands(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("layout_commands") {
        return;
    }
    // Setup
    let block = |id: &str| json!({ "id": id, "type": "block", "content": { "mod": "viewer" } });
    let layout = json!({ "id": "root", "type": "row", "children": [
        block("side"),
        { "id": "stack", "type": "stack", "active": "one", "children": [block("one"), block("two")] },
    ]});
    let (view, cx) = open_window(cx, "viewer", "export default () => null;", layout);
    let node = |id: &str, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, _| serde_json::to_value(this.chrome.find(id).unwrap()).unwrap())
    };

    // Hide
    for (command, hidden) in
        [("layout.hide", true), ("layout.hide", true), ("layout.show", false), ("layout.toggle", true), ("layout.toggle", false)]
    {
        script(&view, cx, command, json!({ "id": "side" }));
        assert_eq!(node("side", cx)["hidden"].as_bool().unwrap_or(false), hidden, "{command}");
    }

    // Resize
    script(&view, cx, "layout.resize", json!({ "id": "side", "px": 120 }));
    assert_eq!(node("side", cx)["size"], json!({ "px": 120.0 }));
    script(&view, cx, "layout.resize", json!({ "id": "side", "weight": 2 }));
    assert_eq!(node("side", cx)["size"], json!({ "weight": 2.0 }));

    // Select
    script(&view, cx, "layout.select", json!({ "stack": "stack", "child": "two" }));
    assert_eq!(node("stack", cx)["active"], "two");

    for (command, args) in [
        ("layout.hide", json!({ "id": "nope" })),
        ("layout.resize", json!({ "id": "nope", "px": 1 })),
        ("layout.select", json!({ "stack": "stack", "child": "nope" })),
        ("layout.reset", json!({ "name": "test" })),
        ("layout.set", json!({ "layout": { "type": "nonsense" } })),
        ("app.theme", json!({ "name": "nope" })),
    ] {
        refusal(&view, cx, command, args);
    }

    // Replace
    script(&view, cx, "layout.set", json!({ "layout": block("only") }));
    let saved = std::fs::read_to_string(crate::mods::app_dir().join("layouts/test.json")).unwrap();
    assert_eq!(node("only", cx)["content"]["mod"], "viewer");
    assert_eq!(serde_json::from_str::<super::Node>(&saved).unwrap().id, "only");
}

#[test]
fn zoom_and_theme_commands_are_saved() {
    in_own_process("look_commands");
}

#[gpui::test]
fn look_commands(cx: &mut gpui::TestAppContext) {
    use crate::layout::ThemeChoice;
    use serde_json::json;
    if !running_alone("look_commands") {
        return;
    }
    let (view, cx) = open_tabs(cx, &["a"]);
    let zoom = || crate::settings::load_person().unwrap().zoom;

    for (command, expected) in [("app.zoom_in", 1.1), ("app.zoom_in", 1.2), ("app.zoom_out", 1.1), ("app.zoom_reset", 1.0)] {
        script(&view, cx, command, json!({}));
        assert_eq!((zoom(), crate::settings::zoom()), (expected, expected), "{command}");
    }

    script(&view, cx, "app.theme", json!({ "name": "moss" }));
    script(&view, cx, "app.theme", json!({ "name": "paper" }));
    let theme = view.update(cx, |this, _| this.chrome.look.theme.clone());
    assert_eq!(theme, Some(ThemeChoice::Pair { light: "paper".into(), dark: "moss".into() }));
}

#[test]
fn a_command_is_refused_when_its_name_or_arguments_are_wrong() {
    in_own_process("command_validation");
}

#[gpui::test]
fn command_validation(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("command_validation") {
        return;
    }
    let (view, cx) = open_tabs(cx, &["a", "b"]);

    for (command, args, why) in [
        ("tab.fly", json!({}), "unknown command"),
        ("viewer.jump", json!({}), "unknown command"),
        ("tab.next:2", json!({}), "unexpected shorthand"),
        ("tab.rename", json!({}), "needs name"),
        ("tab.next", json!({ "sideways": 1 }), "sideways"),
    ] {
        let error = refusal(&view, cx, command, args);
        assert!(error.contains(why), "{command}: {error}");
    }
    assert_eq!(script(&view, cx, "tab.select:2", json!({})), json!({ "ok": true }));
    assert_eq!(active_tab(&view, cx), "b");

    // Without a loaded layout document, nothing in it may change.
    view.update(cx, |this, _| this.documents.get_mut("").unwrap().available = false);
    for (command, args) in
        [("tab.close", json!({})), ("tab.move", json!({ "by": 1 })), ("space.rename", json!({ "name": "x" }))]
    {
        refusal(&view, cx, command, args);
    }
    assert_eq!(view.update(cx, |this, _| this.model.tabs().count()), 2);
}

#[test]
fn a_person_who_renames_is_asked_for_the_name_starting_from_the_current_one() {
    in_own_process("rename_prompts");
}

#[gpui::test]
fn rename_prompts(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("rename_prompts") {
        return;
    }
    let (view, cx) = open_tabs(cx, &["a"]);
    script(&view, cx, "tab.rename", json!({ "name": "build" }));
    script(&view, cx, "pane.rename", json!({ "name": "logs" }));

    for (command, title, value, target) in [
        ("space.rename", "rename space", "test", json!({ "id": "space" })),
        ("tab.rename", "rename tab", "build", json!({ "id": "a" })),
        ("pane.rename", "rename pane", "logs", json!({ "pane": "p-a" })),
    ] {
        view.update_in(cx, |this, window, cx| {
            // Execute
            let reply = this.run_as(command, json!({}), true, window, cx);

            // Assert
            assert_eq!(reply, json!({ "asked": "name" }));
            let props = &this.copies[&this.overlays.last().unwrap().slot].inst.props;
            assert_eq!((&props["title"], &props["value"]), (&json!(title), &json!(value)));
            assert_eq!(props["command"], json!({ "name": command, "args": target }));
            this.close_overlay("rename", window, cx);
        });
    }
}

#[test]
fn the_control_socket_lists_the_spaces_with_their_tabs_and_terminals() {
    in_own_process("control_list");
}

#[gpui::test]
fn control_list(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("control_list") {
        return;
    }
    // Setup
    let (view, cx) = open_tabs(cx, &["a", "b"]);
    view.update(cx, |this, _| {
        for (terminal, record) in [
            ("t-a", json!({ "name": "agent" })),
            ("helper-2", json!({ "parent": "t-a" })),
            ("helper-1", json!({ "parent": "t-a" })),
        ] {
            this.live.insert(terminal.into(), serde_json::from_value(record).unwrap());
        }
    });
    script(&view, cx, "tab.settle", json!({ "id": "b" }));

    view.update_in(cx, |this, window, cx| {
        // Execute
        let listed = this.control(json!({ "ls": true }), window, cx);
        let ran = this.control(json!({ "do": "tab.rename", "args": { "name": "one" } }), window, cx);
        let unknown = this.control(json!({ "dance": true }), window, cx);

        // Assert
        let space = &listed["spaces"][0];
        assert_eq!((&space["id"], &space["name"], &space["active"]), (&json!("space"), &json!("test"), &json!(true)));
        let tabs = space["tabs"].as_array().unwrap();
        let states: Vec<_> = tabs.iter().map(|tab| (&tab["id"], &tab["active"], &tab["settled"])).collect();
        assert_eq!(
            states,
            [(&json!("a"), &json!(true), &json!(false)), (&json!("b"), &json!(false), &json!(true))]
        );
        let terminal = &tabs[0]["terminals"][0];
        assert_eq!((&terminal["terminal"], &terminal["pane"]), (&json!("t-a"), &json!("p-a")));
        assert_eq!((&terminal["name"], &terminal["sub_agents"]), (&json!("agent"), &json!(["helper-1", "helper-2"])));
        assert_eq!(ran, json!({ "ok": true }));
        assert_eq!(this.model.tab("a").unwrap().name, "one");
        assert!(unknown["error"].as_str().unwrap().starts_with("expected"));
    });
}

#[test]
fn terminals_start_labeled_with_their_place_and_leave_it_when_parked_or_killed() {
    in_own_process("terminal_lifecycle");
}

#[gpui::test]
fn terminal_lifecycle(cx: &mut gpui::TestAppContext) {
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    if !running_alone("terminal_lifecycle") {
        return;
    }
    // Setup
    let (view, cx) = open_tabs(cx, &["a"]);
    let calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let (asked, mut started) = (calls.clone(), 0);
    let core = crate::hc::answering(move |method, params| {
        asked.lock().unwrap().push((method.to_owned(), params.clone()));
        started += usize::from(method == "terminal.run");
        json!({ "address": format!("new{started}") })
    });
    view.update(cx, |this, _| this.core = core);
    let called = |method: &str, cx: &mut gpui::VisualTestContext| -> Vec<Value> {
        cx.run_until_parked();
        let calls = std::mem::take(&mut *calls.lock().unwrap());
        calls.into_iter().filter(|(name, _)| name == method).map(|(_, params)| params).collect()
    };

    // Execute, assert: a tab and a pane beside it
    let tab = script(&view, cx, "tab.new", json!({ "argv": ["top"], "folder": "/tmp", "name": "watch" }));
    let run = called("terminal.run", cx).remove(0);
    assert_eq!((run["labels"]["herdr.space"].as_str(), &run["labels"]["herdr.tab"]), (Some("space"), &tab["tab"]));
    assert_eq!(run["cwd"], "/tmp");
    assert!(run["argv"].as_array().unwrap().contains(&json!("top")));
    assert_eq!((tab["terminal"].as_str(), active_tab(&view, cx)), (Some("new1"), tab["tab"].as_str().unwrap().into()));

    let pane = script(&view, cx, "pane.split", json!({ "direction": "right" }));
    let run = called("terminal.run", cx).remove(0);
    assert_eq!((&run["labels"]["herdr.tab"], run["cwd"].as_str()), (&tab["tab"], Some("/tmp")), "it opens where the split pane is");
    let shown = |terminal: &str, cx: &mut gpui::VisualTestContext| view.update(cx, |this, _| this.model.pane_of(terminal));
    assert_eq!(shown("new2", cx).as_deref(), pane["pane"].as_str());

    // Park: the terminal keeps running without a pane
    let reply = script(&view, cx, "terminal.park", json!({ "terminal": "new2" }));
    assert_eq!(reply, json!({ "pending": true, "terminal": "new2" }));
    let again = refusal(&view, cx, "terminal.park", json!({ "terminal": "new2" }));
    assert!(again.contains("in progress"), "{again}");
    let label = called("terminal.label", cx).remove(0);
    assert_eq!(label, json!({ "terminal": "new2", "labels": { "herdr.space": "", "herdr.tab": "" } }));
    assert_eq!((shown("new2", cx), shown("new1", cx).is_some()), (None, true));

    // Labels and a kill that takes the agents a terminal started along
    view.update(cx, |this, _| {
        for (terminal, record) in [("new1", json!({})), ("helper", json!({ "parent": "new1" }))] {
            this.live.insert(terminal.into(), serde_json::from_value(record).unwrap());
        }
    });
    script(&view, cx, "terminal.pin", json!({ "terminal": "new1", "pinned": true }));
    script(&view, cx, "terminal.right_click", json!({ "terminal": "new1", "to": "program" }));
    let labels: Vec<Value> = called("terminal.label", cx).into_iter().map(|params| params["labels"].clone()).collect();
    assert!(labels.contains(&json!({ "herdr.pinned": "1" })) && labels.contains(&json!({ "herdr.right-click": "program" })));
    script(&view, cx, "terminal.kill", json!({ "terminal": "new1" }));
    assert_eq!(called("terminal.kill", cx), [json!({ "terminal": "new1" }), json!({ "terminal": "helper" })]);
}

#[test]
fn an_agent_on_screen_is_marked_seen_once_per_turn_while_the_window_is_active() {
    in_own_process("shared_seen");
}

#[gpui::test]
fn shared_seen(cx: &mut gpui::TestAppContext) {
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    if !running_alone("shared_seen") {
        return;
    }
    // Setup
    let (view, cx) = open_tabs(cx, &["a", "b"]);
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let asked = seen.clone();
    let core = crate::hc::answering(move |method, params| {
        if method == "terminal.label" {
            asked.lock().unwrap().push(json!([params["terminal"], params["labels"]["herdr.seen"]]));
        }
        json!({})
    });
    let look = |active: bool, turn: u64, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, cx| {
            this.window_active = active;
            for terminal in ["t-a", "t-b"] {
                this.live.insert(terminal.into(), json!({}));
                let agent = this.model.agents.entry(terminal.into()).or_default();
                (agent.word, agent.turn) = (Some("idle".into()), turn);
            }
            this.share_seen(cx);
        });
        cx.run_until_parked();
        std::mem::take(&mut *seen.lock().unwrap())
    };
    view.update(cx, |this, _| this.core = core);

    // Execute, assert
    assert_eq!(look(false, 1, cx), Vec::<Value>::new(), "nobody watches an inactive window");
    assert_eq!(look(true, 1, cx), [json!(["t-a", "1"])], "the hidden tab was not looked at");
    assert_eq!(look(true, 1, cx), Vec::<Value>::new());
    assert_eq!(look(true, 2, cx), [json!(["t-a", "2"])]);
}

#[test]
fn an_edited_layout_file_is_saved_unless_someone_else_changed_it_meanwhile() {
    in_own_process("layout_save_conflict");
}

#[gpui::test]
fn layout_save_conflict(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("layout_save_conflict") {
        return;
    }
    let block = |id: &str| json!({ "id": id, "type": "block", "content": { "mod": "viewer" } });
    let layout = json!({ "id": "root", "type": "row", "children": [block("one"), block("two")] });
    let (view, cx) = open_window(cx, "viewer", "export default () => null;", layout);
    let file = crate::mods::app_dir().join("layouts/test.json");
    let remove = |id: &str, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, _| {
            this.chrome_mut().remove(id);
            this.save();
        });
        std::fs::read_to_string(&file).unwrap()
    };

    let saved = remove("one", cx);
    let node: super::Node = serde_json::from_str(&saved).unwrap();
    assert!(node.find("one").is_none() && node.find("two").is_some());

    let theirs = json!({ "id": "root", "type": "row", "children": [block("three"), block("two")] }).to_string();
    std::fs::write(&file, &theirs).unwrap();
    assert_eq!(remove("two", cx), theirs);
}

#[test]
fn a_frames_header_mod_is_told_which_pane_and_terminal_it_heads() {
    use serde_json::json;
    let pane = crate::model::pane("p1", "t1");

    let (slot, header) = super::pane_header_mod(&pane, "title", &json!({ "size": 2 }));
    let (_, bare) = super::pane_header_mod(&pane, "title", &json!(null));

    assert_eq!((slot.as_str(), header.name.as_str()), ("p1#frame", "title"));
    assert_eq!(header.props, json!({ "size": 2, "pane": "p1", "terminal": "t1" }));
    assert_eq!(bare.props, json!({ "pane": "p1", "terminal": "t1" }));
}

#[test]
fn a_veil_fades_a_programs_background_toward_the_themes() {
    use crate::vt::Rgb;
    let theme = crate::vt::theme().bg;
    let program = Rgb(200, 100, 50);
    let veiled = |veil| super::AppWindow::veiled_program_background(program, veil);

    assert_eq!(veiled(None), program);
    assert_eq!(veiled(Some(0.)), program);
    assert_eq!(veiled(Some(1.)), theme);
    let quarter = |from: u8, to: u8| (f32::from(from) * 0.75 + f32::from(to) * 0.25).round() as u8;
    assert_eq!(
        veiled(Some(0.25)),
        Rgb(quarter(program.0, theme.0), quarter(program.1, theme.1), quarter(program.2, theme.2))
    );
}

#[test]
fn a_folders_repository_and_branch_come_from_git() {
    // Setup
    let root = std::env::temp_dir().join(format!("egregore-ui-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (repo, plain) = (root.join("repo"), root.join("plain"));
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(&plain).unwrap();
    let git = |args: &[&str]| {
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"];
        let run = std::process::Command::new("git").arg("-C").arg(&repo).args(identity).args(args).output().unwrap();
        assert!(run.status.success(), "{run:?}");
    };
    git(&["init", "--quiet", "--initial-branch", "work"]);
    git(&["commit", "--quiet", "--allow-empty", "--message", "first"]);
    let repo = repo.canonicalize().unwrap();
    let info = |folder: &std::path::Path, home: &str| {
        let (info, asked_again) = super::folder_info(folder.to_str().unwrap(), home, None);
        (info.top, info.branch, asked_again)
    };
    let (top, inside, outside) = (repo.to_str().unwrap().to_owned(), repo.join("src"), plain.to_str().unwrap().to_owned());

    // Execute, assert
    assert_eq!(info(&inside, "/home/me"), (top.clone(), Some("work".into()), true));
    assert_eq!(info(&plain, "/home/me"), (outside, None, false));
    assert_eq!(info(&repo, &top), (top.clone(), None, false), "a home under git is not a project");
    git(&["checkout", "--quiet", "--detach"]);
    assert_eq!(info(&repo, "/home/me"), (top, None, true));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_reread_layout_keeps_unsent_changes_unless_another_screen_changed_it() {
    in_own_process("reread_layout");
}

#[gpui::test]
fn reread_layout(cx: &mut gpui::TestAppContext) {
    use crate::mirror::Document;
    use crate::mirror_sync::Outcome;
    if !running_alone("reread_layout") {
        return;
    }
    // Setup: the tab "mine" is not sent yet.
    let (view, cx) = open_tabs(cx, &["shared"]);
    let sent = view.update(cx, |this, _| {
        let sent = Document::capture(&this.model, None);
        let slot = this.documents.get_mut("").unwrap();
        (slot.document, slot.version) = (Some(sent.clone()), 4);
        this.model.add_tab_unselected("space", super::Tab::new("mine", "", "p-mine", "t-mine"));
        sent
    });
    let read = |version: u64, cx: &mut gpui::VisualTestContext| {
        let result = vec![(String::new(), Outcome::Read(sent.clone(), version))];
        let replaced = view.update_in(cx, |this, window, cx| this.documents_updated(None, result, window, cx));
        let tabs = view.update(cx, |this, _| this.model.tabs().map(|tab| tab.id.clone()).collect::<Vec<_>>());
        (replaced, tabs, open_overlays(&view, cx).len())
    };

    // Execute
    let same = read(4, cx);
    let newer = read(5, cx);

    // Assert
    assert_eq!(same, (false, vec!["shared".to_owned(), "mine".to_owned()], 0));
    assert_eq!(newer, (true, vec!["shared".to_owned()], 1), "the notice says another screen changed it");
}

#[test]
fn a_pane_whose_terminal_is_gone_closes_once_the_core_confirms_it() {
    in_own_process("gone_terminals");
}

#[gpui::test]
fn gone_terminals(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("gone_terminals") {
        return;
    }
    // Setup: only "live" is in the list of running terminals.
    let (view, cx) = open_tabs(cx, &["live", "exited", "unsure"]);
    let core = crate::hc::answering(|_, params| match params["terminal"].as_str() {
        Some("t-exited") => json!({ "state": "finished", "reason": "exited" }),
        _ => json!({ "state": "running" }),
    });

    // Execute
    view.update_in(cx, |this, window, cx| {
        this.core = core;
        this.live.insert("t-live".into(), json!({}));
        this.reconcile(window, cx);
    });
    cx.run_until_parked();

    // Assert
    let panes = ["t-live", "t-exited", "t-unsure"]
        .map(|terminal| view.update(cx, |this, _| this.model.pane_of(terminal).is_some()));
    assert_eq!(panes, [true, false, true]);
}

#[test]
fn a_remote_agent_starts_in_powershell_where_the_machine_has_no_sh() {
    in_own_process("remote_without_sh");
}

#[gpui::test]
fn remote_without_sh(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    if !running_alone("remote_without_sh") {
        return;
    }
    // Setup: no machine has the program "sh".
    let (view, cx) = open_tabs(cx, &["a"]);
    let started = Arc::new(Mutex::new(Vec::<String>::new()));
    let asked = started.clone();
    let core = crate::hc::answering(move |_, params| {
        let program = params["argv"][0].as_str().unwrap().to_owned();
        let found = program != "sh" && program != "broken";
        asked.lock().unwrap().push(program.clone());
        if found { json!({ "address": "new" }) } else { json!({ "error": format!("{program}: not found") }) }
    });
    view.update(cx, |this, _| {
        this.core = core;
        this.documents.entry("box".into()).or_default().available = true;
    });
    let start = |argv: &[&str], on: Option<&str>, cx: &mut gpui::VisualTestContext| {
        let argv = argv.iter().map(|part| part.to_string()).collect();
        let result = view.update_in(cx, |this, window, _| {
            this.spawn(Some(argv), String::new(), false, "space", "a", on, None, window)
        });
        (result.is_ok(), std::mem::take(&mut *started.lock().unwrap()))
    };
    let programs = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
    let agent = ["sh", "-c", "exec \"$@\"", "sh", "claude"];

    // Execute, assert
    assert_eq!(start(&agent, Some("box"), cx), (true, programs(&["sh", "powershell.exe"])));
    assert_eq!(start(&agent, None, cx), (false, programs(&["sh"])), "this machine has no PowerShell to try");
    assert_eq!(start(&["broken"], Some("box"), cx), (false, programs(&["broken"])));
}

#[test]
fn a_shipped_layout_takes_a_new_theme_and_refuses_other_edits() {
    in_own_process("shipped_layout_theme");
}

#[gpui::test]
fn shipped_layout_theme(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("shipped_layout_theme") {
        return;
    }
    let (view, cx) = open_tabs(cx, &["a"]);
    view.update(cx, |this, _| this.layout_name = super::shipped_layouts()[0].to_owned());
    let shown = |cx: &mut gpui::VisualTestContext| view.update(cx, |this, _| serde_json::to_value(&this.chrome).unwrap());

    for theme in ["moss", "paper", "paper"] {
        let mut layout = shown(cx);
        layout["theme"] = json!(theme);
        script(&view, cx, "layout.set", json!({ "layout": layout }));
        assert_eq!(shown(cx)["theme"], theme);
    }

    let mut layout = shown(cx);
    layout["padding"] = json!(40);
    let why = refusal(&view, cx, "layout.set", json!({ "layout": layout }));
    assert!(why.contains("clone one"), "{why}");
    assert_eq!(shown(cx)["padding"], serde_json::Value::Null);
}

#[test]
fn a_pane_resize_moves_the_divider_the_way_it_is_told() {
    in_own_process("pane_resize_directions");
}

#[gpui::test]
fn pane_resize_directions(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("pane_resize_directions") {
        return;
    }
    // Setup: "p-a" is at the top left, "below" under it, and "beside" right of both.
    let (view, cx) = open_tabs(cx, &["a"]);
    cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(800.)));
    view.update_in(cx, |this, window, cx| {
        let root = &mut this.model.tab_mut("a").unwrap().root;
        root.split("p-a", super::Axis::Row, crate::model::pane("beside", "t2"), "row".into());
        root.split("p-a", super::Axis::Column, crate::model::pane("below", "t3"), "column".into());
        this.sync(window, cx);
    });
    let area = |cx: &mut gpui::VisualTestContext| {
        redraw(cx);
        let size = view.update(cx, |this, _| this.bounds.borrow()["p-a"].size);
        (f32::from(size.width).round() as i32, f32::from(size.height).round() as i32)
    };

    for (pane, direction, (wider, taller)) in [
        ("p-a", "right", (30, 0)),
        ("beside", "left", (-30, 0)),
        ("p-a", "down", (0, 30)),
        ("below", "up", (0, -30)),
    ] {
        let before = area(cx);
        script(&view, cx, "pane.resize", json!({ "pane": pane, "direction": direction, "px": 30 }));
        let after = area(cx);
        assert_eq!((after.0 - before.0, after.1 - before.1), (wider, taller), "{pane} {direction}");
    }
}

#[test]
fn the_status_names_what_is_shown_and_every_error_until_its_cause_is_gone() {
    in_own_process("window_status");
}

#[gpui::test]
fn window_status(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("window_status") {
        return;
    }
    // Setup
    let (view, cx) = open_tabs(cx, &["a"]);
    script(&view, cx, "app.zoom_in", json!({}));
    std::fs::write(super::file("keys.error"), "keys.json: no such command").unwrap();
    view.update_in(cx, |this, window, cx| {
        this.sync_folders(window, cx);
        this.documents.entry("box".into()).or_default().error = Some("box is offline".into());
        this.link_errors.insert("viewer".into(), "it threw".into());
        this.link_errors.insert("deleted-mod".into(), "it threw".into());
        this.sync_folders(window, cx);
    });

    // Execute
    let status = view.update_in(cx, |this, window, cx| this.control(json!({ "status": true }), window, cx));

    // Assert
    assert_eq!((&status["zoom"], &status["tab"], &status["layout"]), (&json!(1.1), &json!("a"), &json!("test")));
    assert_eq!((&status["space"], &status["overlays"]), (&json!("space"), &json!([])));
    let errors = status["errors"].as_array().unwrap();
    for error in ["keys.json: no such command", "layout box: box is offline", "mod viewer: link.js: it threw"] {
        assert!(errors.contains(&json!(error)), "{error:?} is not in {errors:?}");
    }
    assert!(!errors.iter().any(|error| error.as_str().unwrap().contains("deleted-mod")), "{errors:?}");
}
