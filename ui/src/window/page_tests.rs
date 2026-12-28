/// A page's mod. Its counting copy counts 3, then records what `pages()` lists.
const INBOX: &str = r#"
import { View, div } from "gpui-kit";
import { pages, props, setPageCount, setShared } from "herdr";
export default class Inbox extends View {
  init() {
    if (props()?.part !== "count") return;
    setPageCount(3);
    setShared("probe.pages", pages());
  }
  render() { return div(); }
}
"#;

/// Adds the Inbox page. The window reads it when it starts.
fn add_inbox_page() {
    let folder = crate::mods::app_dir().join("mods/inbox");
    std::fs::create_dir_all(&folder).unwrap();
    let page = r#"{"name":"Inbox","icon":"mods/inbox/inbox.svg","count":true}"#;
    std::fs::write(folder.join("mod.json"), format!(r#"{{"place":"none","page":{page}}}"#)).unwrap();
    std::fs::write(folder.join("main.js"), INBOX).unwrap();
}

fn open_with_inbox(
    cx: &mut gpui::TestAppContext,
    layout: serde_json::Value,
) -> (gpui::Entity<super::AppWindow>, &mut gpui::VisualTestContext) {
    add_inbox_page();
    let (view, cx) = open_window(cx, "viewer", "export default () => null;", layout);
    view.update_in(cx, |this, window, cx| {
        this.documents.entry(String::new()).or_default().available = true;
        this.sync(window, cx);
    });
    cx.run_until_parked();
    (view, cx)
}

fn tab_block() -> serde_json::Value {
    serde_json::json!({ "id": "main", "type": "block", "content": { "tab": "active" } })
}

#[test]
fn a_page_counts_before_anyone_opens_it() {
    in_own_process("page_counts_unopened");
}

#[gpui::test]
fn page_counts_unopened(cx: &mut gpui::TestAppContext) {
    if !running_alone("page_counts_unopened") {
        return;
    }
    let (_view, _cx) = open_with_inbox(cx, tab_block());

    let listed = serde_json::json!([{ "mod": "inbox", "name": "Inbox", "icon": "mods/inbox/inbox.svg", "count": 3 }]);
    assert_eq!(crate::mods::shared("probe.pages"), Some(listed));
}

#[test]
fn page_open_reuses_one_tab_in_a_space_of_this_computer() {
    in_own_process("page_open_reuses_its_tab");
}

#[gpui::test]
fn page_open_reuses_its_tab(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("page_open_reuses_its_tab") {
        return;
    }
    let (view, cx) = open_with_inbox(cx, tab_block());
    view.update_in(cx, |this, window, cx| {
        this.model.add_space("here", "here", "/", super::Tab::new("a", "a", "pa", "t1"));
        this.model.add_space("far", "far", "/", super::Tab::new("b", "b", "pb", "server/t2"));
        this.model.space_mut("far").unwrap().machine = Some("server".into());
        this.sync(window, cx);
    });

    let opened = script(&view, cx, "page.open", json!({ "name": "Inbox" }));
    assert_eq!(opened["space"], "here", "{opened}");
    script(&view, cx, "space.select", json!({ "id": "far" }));
    let again = script(&view, cx, "page.open", json!({ "name": "Inbox" }));
    assert_eq!(again, opened);
    assert_eq!(script(&view, cx, "page.open", json!({ "name": "Inbox", "mod": "inbox" })), opened);
    assert_eq!(refusal(&view, cx, "page.open", json!({ "name": "x" })), r#"no page "x""#);
    assert_eq!(refusal(&view, cx, "page.open", json!({ "name": "Inbox", "mod": "other" })), r#"no page "Inbox""#);

    view.update(cx, |this, _| {
        let space = this.model.space("here").unwrap();
        assert_eq!(space.tabs.len(), 2);
        assert_eq!(this.model.active.as_deref(), Some("here"));
        assert_eq!(space.active_tab().unwrap().name, "Inbox");
        // Herdr reads a mod pane as its mod and props alone.
        let shared = serde_json::to_string(&crate::mirror::Document::capture(&this.model, None)).unwrap();
        assert!(shared.contains(r#""content":{"mod":"inbox"}"#), "{shared}");
    });
}

#[test]
fn page_open_makes_a_space_when_there_is_none() {
    in_own_process("page_open_without_a_space");
}

#[gpui::test]
fn page_open_without_a_space(cx: &mut gpui::TestAppContext) {
    if !running_alone("page_open_without_a_space") {
        return;
    }
    let (view, cx) = open_with_inbox(cx, tab_block());

    let opened = script(&view, cx, "page.open", serde_json::json!({ "name": "Inbox" }));

    view.update(cx, |this, _| {
        assert_eq!(this.model.spaces.len(), 1, "{opened}");
        let space = &this.model.spaces[0];
        assert_eq!((space.folder.clone(), space.tabs.len()), (super::home(), 1));
        assert_eq!(space.tabs[0].name, "Inbox");
    });
}

#[test]
fn a_labelled_pane_takes_its_header_only_in_a_wide_window() {
    in_own_process("labelled_pane_header");
}

#[gpui::test]
fn labelled_pane_header(cx: &mut gpui::TestAppContext) {
    use gpui::{px, size};
    use serde_json::json;
    if !running_alone("labelled_pane_header") {
        return;
    }
    let probe = r#"
import { View, div } from "gpui-kit";
import { props, setShared } from "herdr";
export default class Probe extends View {
  render() {
    setShared("probe." + props().pane, props().part ?? "plain");
    return div().size_full();
  }
}
"#;
    let layout = json!({ "id": "main", "type": "block", "content": { "tab": "active", "pane": {
        "header": { "content": { "mod": "probe" }, "height": 32 },
        "labelled_headers": [{ "label": "egregore.role=aeon", "wider_than": 860,
            "header": { "content": { "mod": "probe", "props": { "part": "banner" } }, "height": 118 } }]
    } } });
    let (view, cx) = open_window(cx, "probe", probe, layout);
    cx.simulate_resize(size(px(861.0), px(600.0)));
    view.update_in(cx, |this, window, cx| {
        let mut tab = super::Tab::new("a", "a", "pa", "t1");
        let panes = vec![crate::model::pane("pa", "t1"), crate::model::pane("pb", "t2")];
        tab.root = crate::layout::Node::container("a", crate::layout::Axis::Row, panes);
        this.model.add_space("s1", "one", "", tab);
        this.live.insert("t1".into(), json!({ "address": "t1" }));
        this.live.insert("t2".into(), json!({ "address": "t2" }));
        this.sync(window, cx);
    });
    let settle = |cx: &mut gpui::VisualTestContext| {
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    };
    let headers = || ["probe.pa", "probe.pb"].map(crate::mods::shared);
    let rows = |cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, cx| ["pa", "pb"].map(|pane| this.terms[pane].view.read(cx).dimensions().1))
    };
    settle(cx);
    assert_eq!(headers(), [Some(json!("plain")), Some(json!("plain"))]);

    // The label arrives after its terminal.
    view.update_in(cx, |this, window, cx| {
        let listed = json!({ "terminals": [
            { "address": "t1", "labels": { "egregore.role": "aeon" } }, { "address": "t2" },
        ] });
        this.terminals_listed(listed, window, cx);
    });
    settle(cx);
    assert_eq!(headers(), [Some(json!("banner")), Some(json!("plain"))]);
    let [aeon, other] = rows(cx);
    assert!(aeon < other, "the banner takes rows from the aeon's pane: {aeon} and {other}");
    view.update_in(cx, |this, window, _| {
        let root = &this.model.tab_of("pa").unwrap().root;
        assert_eq!(this.initial_size(root, "pa", window).map(|size| size.1), Some(aeon), "predicted as drawn");
    });

    cx.simulate_resize(size(px(860.0), px(600.0)));
    settle(cx);
    assert_eq!(headers(), [Some(json!("plain")), Some(json!("plain"))]);
    let [aeon, other] = rows(cx);
    assert_eq!(aeon, other);
}

#[test]
fn pane_go_reaches_a_block_made_focusable_by_its_props() {
    in_own_process("focusable_block_props");
}

#[gpui::test]
fn focusable_block_props(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("focusable_block_props") {
        return;
    }
    let block = |id: &str, props: serde_json::Value| {
        json!({ "id": id, "type": "block", "content": { "mod": "viewer", "props": props } })
    };
    let layout = json!({ "id": "root", "type": "row", "children": [
        block("list", json!({ "focusable": true })), tab_block(), block("plain", json!(null)),
    ] });
    let (view, cx) = open_window(cx, "viewer", "export default () => null;", layout);
    view.update_in(cx, |this, window, cx| {
        this.model.add_space("s1", "one", "", super::Tab::new("a", "a", "pa", "t1"));
        this.sync(window, cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let focused_block = |cx: &mut gpui::VisualTestContext| view.update(cx, |this, _| this.focused_block.clone());

    script(&view, cx, "pane.go", json!({ "direction": "right" }));
    assert_eq!(focused_block(cx), None, "a block without the props stays out of reach");
    script(&view, cx, "pane.go", json!({ "direction": "left" }));
    assert_eq!(focused_block(cx).as_deref(), Some("list"));
}

#[test]
fn a_page_alone_in_its_tab_has_no_pane_header() {
    in_own_process("page_pane_header");
}

#[gpui::test]
fn page_pane_header(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("page_pane_header") {
        return;
    }
    // Setup
    let header = r#"
import { View, div } from "gpui-kit";
import { props, setShared } from "herdr";
export default class Header extends View {
  render() {
    setShared("probe." + props().pane, true);
    return div().size_full();
  }
}
"#;
    add_inbox_page();
    let layout = json!({ "id": "main", "type": "block", "content": { "tab": "active", "pane": {
        "lone": true, "header": { "content": { "mod": "probe" }, "height": 32 }
    } } });
    let (view, cx) = open_window(cx, "probe", header, layout);
    view.update_in(cx, |this, window, cx| {
        this.documents.entry(String::new()).or_default().available = true;
        this.sync(window, cx);
    });
    let settle = |cx: &mut gpui::VisualTestContext| {
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    };

    // Execute
    let opened = script(&view, cx, "page.open", json!({ "name": "Inbox" }));
    settle(cx);
    let pane = opened["pane"].as_str().unwrap().to_owned();
    let alone = crate::mods::shared(&format!("probe.{pane}"));
    view.update_in(cx, |this, window, cx| {
        let space = this.model.space_mut(opened["space"].as_str().unwrap()).unwrap();
        let tab = space.tabs.iter_mut().find(|tab| tab.id == opened["tab"].as_str().unwrap()).unwrap();
        let panes = vec![tab.root.clone(), crate::model::pane("pb", "t1")];
        tab.root = crate::layout::Node::container("split", crate::layout::Axis::Row, panes);
        this.live.insert("t1".into(), json!({ "address": "t1" }));
        this.sync(window, cx);
    });
    settle(cx);
    let split = crate::mods::shared(&format!("probe.{pane}"));

    // Assert
    assert_eq!((alone, split), (None, Some(json!(true))));
}

#[test]
fn a_command_for_a_page_reaches_it_only_while_it_is_on_screen() {
    in_own_process("page_command_delivery");
}

#[gpui::test]
fn page_command_delivery(cx: &mut gpui::TestAppContext) {
    if !running_alone("page_command_delivery") {
        return;
    }
    // Setup
    let (view, cx) = open_with_inbox(cx, tab_block());

    // Execute
    let counting_only = crate::mods::send_command("inbox", "archive");
    script(&view, cx, "page.open", serde_json::json!({ "name": "Inbox" }));
    cx.run_until_parked();
    let shown = crate::mods::send_command("inbox", "archive");

    // Assert
    assert_eq!((counting_only, shown), (false, true));
}
