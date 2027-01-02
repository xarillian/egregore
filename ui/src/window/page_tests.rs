/// A page's mod. Its counting copy counts 3, then records what `pages()` lists.
const NOTES: &str = r#"
import { View, div } from "gpui-kit";
import { pages, setPageCount } from "egregore";
import { props, setShared } from "herdr";
export default class Notes extends View {
  init() {
    if (props()?.part !== "count") return;
    setPageCount(3);
    setShared("probe.pages", pages());
  }
  render() { return div(); }
}
"#;

/// Adds the Notes page. The window reads it when it starts.
fn add_notes_page() {
    let folder = crate::mods::app_dir().join("mods/notes");
    std::fs::create_dir_all(&folder).unwrap();
    let page = r#"{"name":"Notes","icon":"mods/notes/notes.svg","count":true}"#;
    std::fs::write(folder.join("mod.json"), format!(r#"{{"place":"none","page":{page}}}"#)).unwrap();
    std::fs::write(folder.join("main.js"), NOTES).unwrap();
}

/// Draws until the mods have run on what the last draw gave them.
fn settle(cx: &mut gpui::VisualTestContext) {
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}

fn open_with_notes(
    cx: &mut gpui::TestAppContext,
    layout: serde_json::Value,
) -> (gpui::Entity<super::AppWindow>, &mut gpui::VisualTestContext) {
    add_notes_page();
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
    let (_view, _cx) = open_with_notes(cx, tab_block());

    let listed = serde_json::json!({ "mod": "notes", "name": "Notes", "icon": "mods/notes/notes.svg", "count": 3, "listed": true, "shown": false });
    let pages = crate::mods::shared("probe.pages").unwrap();
    assert_eq!(pages.as_array().unwrap().iter().find(|page| page["mod"] == "notes"), Some(&listed));
}

/// Returns the name of what the window shows, and the names of the tabs in every space.
fn shown_and_space_tabs(
    view: &gpui::Entity<super::AppWindow>,
    cx: &mut gpui::VisualTestContext,
) -> (Option<String>, Vec<String>) {
    view.update(cx, |this, _| {
        let tabs = this.model.spaces.iter().flat_map(|space| &space.tabs).map(|tab| tab.name.clone()).collect();
        (this.model.active_tab().map(|tab| tab.name.clone()), tabs)
    })
}

#[test]
fn a_page_opens_once_outside_every_space_and_a_selected_space_takes_its_place() {
    in_own_process("page_open_once");
}

#[gpui::test]
fn page_open_once(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("page_open_once") {
        return;
    }
    // Setup
    let (view, cx) = open_with_notes(cx, tab_block());
    view.update_in(cx, |this, window, cx| {
        this.model.add_space("here", "here", "/", super::Tab::new("a", "work", "pa", "t1"));
        this.sync(window, cx);
    });

    // Execute
    let opened = script(&view, cx, "page.open", json!({ "name": "Notes" }));
    let on_page = shown_and_space_tabs(&view, cx);
    let shared = view.update(cx, |this, _| crate::mirror::Document::capture(&this.model, None));
    script(&view, cx, "space.select", json!({ "id": "here" }));
    let in_space = shown_and_space_tabs(&view, cx);
    let again = script(&view, cx, "page.open", json!({ "name": "Notes", "mod": "notes" }));

    // Assert
    let tabs = vec!["work".to_owned()];
    assert_eq!(on_page, (Some("Notes".into()), tabs.clone()));
    assert_eq!(in_space, (Some("work".into()), tabs));
    assert_eq!(again, opened);
    assert!(!serde_json::to_string(&shared).unwrap().contains("notes"), "the shared layout leaves the page out");
    assert_eq!(refusal(&view, cx, "page.open", json!({ "name": "x" })), r#"no page "x""#);
    assert_eq!(refusal(&view, cx, "page.open", json!({ "name": "Notes", "mod": "other" })), r#"no page "Notes""#);
}

#[test]
fn a_page_neither_closes_nor_splits() {
    in_own_process("page_stays_open");
}

#[gpui::test]
fn page_stays_open(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("page_stays_open") {
        return;
    }
    // Setup
    let (view, cx) = open_with_notes(cx, tab_block());
    let opened = script(&view, cx, "page.open", json!({ "name": "Notes" }));

    // Execute
    let refused = [
        ("tab.close", json!({})),
        ("tab.close", json!({ "id": opened["tab"] })),
        ("pane.close", json!({})),
        ("pane.close", json!({ "pane": opened["pane"] })),
        ("pane.split", json!({ "direction": "right" })),
        ("pane.split", json!({ "direction": "down", "mod": "notes" })),
    ]
    .map(|(command, args)| refusal(&view, cx, command, args));

    // Assert
    assert!(refused.iter().all(|why| why.starts_with("a page does not ")), "{refused:?}");
    assert_eq!(shown_and_space_tabs(&view, cx), (Some("Notes".into()), vec![]));
}

#[test]
fn page_open_shows_the_page_without_making_a_space() {
    in_own_process("page_open_without_a_space");
}

#[gpui::test]
fn page_open_without_a_space(cx: &mut gpui::TestAppContext) {
    if !running_alone("page_open_without_a_space") {
        return;
    }
    // Setup
    let (view, cx) = open_with_session(cx);

    // Execute
    script(&view, cx, "page.open", serde_json::json!({ "name": "Session" }));
    settle(cx);

    // Assert
    assert_eq!(shown_and_space_tabs(&view, cx), (Some("Session".into()), vec![]));
    assert!(view.update(cx, |this, _| this.model.spaces.is_empty()));
    let pages = crate::mods::shared("probe.pages").unwrap();
    let shown: Vec<_> = pages.as_array().unwrap().iter().filter(|page| page["shown"] == true).collect();
    assert_eq!(shown.iter().map(|page| page["mod"].as_str().unwrap()).collect::<Vec<_>>(), ["session"]);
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
fn a_page_has_no_pane_header_and_its_mod_in_a_tab_has_one() {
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
    add_notes_page();
    let layout = json!({ "id": "main", "type": "block", "content": { "tab": "active", "pane": {
        "lone": true, "header": { "content": { "mod": "probe" }, "height": 32 }
    } } });
    let (view, cx) = open_window(cx, "probe", header, layout);
    view.update_in(cx, |this, window, cx| {
        this.documents.entry(String::new()).or_default().available = true;
        this.model.add_space("here", "", "/", super::Tab::new("a", "", "pa", "t1"));
        this.sync(window, cx);
    });

    // Execute
    let mut has_header = |command, args| {
        let opened = script(&view, cx, command, args);
        settle(cx);
        crate::mods::shared(&format!("probe.{}", opened["pane"].as_str().unwrap()))
    };
    let page = has_header("page.open", json!({ "name": "Notes" }));
    let tab = has_header("tab.new", json!({ "mod": "notes" }));

    // Assert
    assert_eq!((page, tab), (None, Some(json!(true))));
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
    let (view, cx) = open_with_notes(cx, tab_block());

    // Execute
    let counting_only = crate::mods::send_command("notes", "archive");
    script(&view, cx, "page.open", serde_json::json!({ "name": "Notes" }));
    cx.run_until_parked();
    let shown = crate::mods::send_command("notes", "archive");

    // Assert
    assert_eq!((counting_only, shown), (false, true));
}

/// A page's mod that shows its props, and draws the terminal they name until it gets the command `hide`.
const SESSION: &str = r#"
import { View, div } from "gpui-kit";
import { Terminal, pages } from "egregore";
import { nextCommand, props, setShared } from "herdr";
export default class Session extends View {
  init(_props, cx) {
    cx.spawn(async cx => {
      for (;;) {
        if (await nextCommand() === "hide") this.hidden = true;
        cx.notify();
      }
    });
  }
  render() {
    setShared("probe.shows", props());
    setShared("probe.pages", pages());
    const terminal = props()?.terminal;
    return div().id("session").size_full().p(20)
      .when(Boolean(terminal) && !this.hidden, el => el.child(Terminal.new("agent", { terminal })));
  }
}
"#;

/// Opens a window with the unlisted page Session.
fn open_with_session(
    cx: &mut gpui::TestAppContext,
) -> (gpui::Entity<super::AppWindow>, &mut gpui::VisualTestContext) {
    let folder = crate::mods::app_dir().join("mods/session");
    std::fs::create_dir_all(&folder).unwrap();
    let page = r#"{"name":"Session","icon":"mods/session/icon.svg","sidebar":"unlisted"}"#;
    std::fs::write(folder.join("mod.json"), format!(r#"{{"place":"none","page":{page}}}"#)).unwrap();
    std::fs::write(folder.join("main.js"), SESSION).unwrap();
    open_with_notes(cx, tab_block())
}

/// Opens the page Session on the terminal `t1`, and returns the page's pane.
fn open_session(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext) -> String {
    let args = serde_json::json!({ "name": "Session", "props": { "terminal": "t1" } });
    let opened = script(view, cx, "page.open", args);
    settle(cx);
    opened["pane"].as_str().unwrap().to_owned()
}

/// Returns the slot and address of each terminal the window has attached.
fn attached(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext) -> Vec<(String, String)> {
    view.update(cx, |this, _| this.terms.iter().map(|(slot, term)| (slot.clone(), term.address.clone())).collect())
}

#[test]
fn page_open_with_other_props_replaces_what_the_page_shows() {
    in_own_process("page_open_props");
}

#[gpui::test]
fn page_open_props(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("page_open_props") {
        return;
    }
    // Setup
    let (view, cx) = open_with_session(cx);
    let mut open = |args| {
        let opened = script(&view, cx, "page.open", args);
        settle(cx);
        let name = view.update(cx, |this, _| this.model.active_tab().unwrap().name.clone());
        (opened, name, crate::mods::shared("probe.shows"))
    };

    // Execute
    let (first, first_name, first_shows) =
        open(json!({ "name": "Session", "title": "#1", "props": { "item": "a#1" } }));
    let (other, other_name, other_shows) =
        open(json!({ "name": "Session", "title": "#2", "props": { "item": "a#2" } }));
    let (kept, kept_name, kept_shows) = open(json!({ "name": "Session" }));

    // Assert
    assert_eq!((&other, &kept), (&first, &first), "each shows in the one page");
    assert_eq!((first_name.as_str(), first_shows), ("#1", Some(json!({ "item": "a#1" }))));
    assert_eq!((other_name.as_str(), other_shows.clone()), ("#2", Some(json!({ "item": "a#2" }))));
    assert_eq!((kept_name.as_str(), kept_shows), ("#2", other_shows));
}

#[test]
fn an_unlisted_page_is_in_pages_and_marked_as_unlisted() {
    in_own_process("page_unlisted");
}

#[gpui::test]
fn page_unlisted(cx: &mut gpui::TestAppContext) {
    if !running_alone("page_unlisted") {
        return;
    }
    // Setup
    let (view, cx) = open_with_session(cx);

    // Execute
    script(&view, cx, "page.open", serde_json::json!({ "name": "Session" }));
    settle(cx);

    // Assert
    let pages = crate::mods::shared("probe.pages").unwrap();
    let listed = |name: &str| pages.as_array().unwrap().iter().find(|page| page["name"] == name).unwrap()["listed"].clone();
    assert_eq!((listed("Session"), listed("Notes")), (false.into(), true.into()));
}

#[test]
fn a_terminal_that_a_page_draws_takes_a_click_and_keys_and_keeps_them_over_a_read() {
    in_own_process("page_terminal_keys");
}

#[gpui::test]
fn page_terminal_keys(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, point, px};
    if !running_alone("page_terminal_keys") {
        return;
    }
    // Setup
    let (view, cx) = open_with_session(cx);
    let pane = open_session(&view, cx);
    let slot = format!("{pane}#terminal:agent");
    assert_eq!(attached(&view, cx), [(slot.clone(), "t1".to_owned())]);
    let term = view.update(cx, |this, _| this.terms[&slot].view.clone());
    let frames = term.update(cx, |term, _| term.connect_test_program());

    // Execute
    cx.simulate_click(point(px(300.), px(300.)), Modifiers::default());
    settle(cx);
    cx.simulate_input("a");
    view.update(cx, |this, cx| this.refresh_mods(cx));
    settle(cx);
    cx.simulate_input("b");

    // Assert
    assert_eq!(super::TerminalView::typed_input(frames), "ab");
    cx.update(|window, cx| {
        assert!(term.read(cx).on_screen_this_frame());
        assert!(term.read(cx).owns_keyboard_focus(window, cx));
    });
}

#[test]
fn a_terminal_stays_on_screen_in_frames_that_reuse_the_pages_view() {
    in_own_process("page_terminal_cached");
}

#[gpui::test]
fn page_terminal_cached(cx: &mut gpui::TestAppContext) {
    if !running_alone("page_terminal_cached") {
        return;
    }
    // Setup
    let (view, cx) = open_with_session(cx);
    let pane = open_session(&view, cx);
    let slot = format!("{pane}#terminal:agent");

    // Execute: only the window draws.
    for _ in 0..3 {
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    // Assert
    assert_eq!(attached(&view, cx), [(slot.clone(), "t1".to_owned())]);
    assert!(view.update(cx, |this, cx| this.terms[&slot].view.read(cx).on_screen_this_frame()));
    assert_eq!(view.update(cx, |this, _| this.visible_addresses()), ["t1"]);
}

#[test]
fn a_terminal_detaches_when_its_page_stops_drawing_it_or_leaves_the_screen() {
    in_own_process("page_terminal_detaches");
}

#[gpui::test]
fn page_terminal_detaches(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("page_terminal_detaches") {
        return;
    }
    // Setup
    let (view, cx) = open_with_session(cx);
    let pane = open_session(&view, cx);
    let shown = attached(&view, cx);

    // Execute
    script(&view, cx, "page.open", json!({ "name": "Notes" }));
    settle(cx);
    let on_another_page = attached(&view, cx);
    open_session(&view, cx);
    let again = attached(&view, cx);
    crate::mods::send_command("session", "hide");
    settle(cx);

    // Assert
    let terminal = [(format!("{pane}#terminal:agent"), "t1".to_owned())];
    assert_eq!((shown.as_slice(), again.as_slice()), (&terminal[..], &terminal[..]));
    assert_eq!((on_another_page, attached(&view, cx)), (vec![], vec![]));
}

#[test]
fn a_page_changes_to_the_terminal_that_its_new_props_name() {
    in_own_process("page_terminal_changes");
}

#[gpui::test]
fn page_terminal_changes(cx: &mut gpui::TestAppContext) {
    if !running_alone("page_terminal_changes") {
        return;
    }
    // Setup
    let (view, cx) = open_with_session(cx);
    let pane = open_session(&view, cx);

    // Execute
    let args = serde_json::json!({ "name": "Session", "props": { "terminal": "t2" } });
    script(&view, cx, "page.open", args);
    settle(cx);

    // Assert
    let slot = format!("{pane}#terminal:agent");
    assert_eq!(attached(&view, cx), [(slot.clone(), "t2".to_owned())]);
    assert!(view.update(cx, |this, cx| this.terms[&slot].view.read(cx).on_screen_this_frame()));
}

#[test]
fn a_page_stays_when_the_terminal_it_draws_ends() {
    in_own_process("page_terminal_ends");
}

#[gpui::test]
fn page_terminal_ends(cx: &mut gpui::TestAppContext) {
    if !running_alone("page_terminal_ends") {
        return;
    }
    // Setup
    let (view, cx) = open_with_session(cx);
    let pane = open_session(&view, cx);

    // Execute
    view.update_in(cx, |this, window, cx| {
        let slot = format!("{pane}#terminal:agent");
        this.terms[&slot].view.update(cx, |term, _| term.ended = Some("exited".into()));
        this.terminal_ended(&slot, window, cx);
    });
    settle(cx);

    // Assert
    assert!(view.update(cx, |this, _| this.model.tab_of(&pane).is_some()));
}
