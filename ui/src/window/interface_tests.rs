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
            this.start_interface(argv, "/work".into(), beside, window).unwrap();
            let terminals = |tab: &crate::model::Tab| -> Vec<String> {
                tab.root.terminals().iter().filter_map(|n| n.terminal()).map(str::to_owned).collect()
            };
            let spaces: Vec<_> =
                this.model.spaces.iter().map(|s| s.tabs.iter().map(terminals).collect::<Vec<_>>()).collect();
            let focused = this.model.focused_pane().and_then(|pane| this.model.address_of(&pane));
            (spaces, focused.unwrap())
        })
    };
    view.update(cx, |this, _| {
        this.core = core;
        // The offline core the window opened on refused its layout document.
        let mut local = crate::mirror_sync::Slot::default();
        local.connection(true, None, None);
        local.available = true;
        this.documents.insert(String::new(), local);
    });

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
