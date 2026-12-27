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
        // The last tab takes its space along.
        ("tab.close", json!({ "id": "a" })),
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
        ("app.config", json!({}), "config"),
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
