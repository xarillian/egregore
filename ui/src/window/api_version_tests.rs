/// A mod that records which version of its code runs.
fn version_probe(name: &str, code: &str) -> String {
    format!(
        r#"
import {{ View, div }} from "gpui-kit";
import {{ setShared }} from "herdr";
export default class Probe extends View {{
  init() {{ setShared("probe.{name}", "{code}"); }}
  render() {{ return div(); }}
}}
"#
    )
}

/// Writes the mod `name`, which needs `api_version` or else names none.
fn write_versioned_mod(name: &str, code: &str, api_version: Option<u32>) {
    let folder = crate::mods::app_dir().join("mods").join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let mut manifest = serde_json::json!({ "place": "none" });
    if let Some(version) = api_version {
        manifest["api_version"] = version.into();
    }
    std::fs::write(folder.join("mod.json"), manifest.to_string()).unwrap();
    std::fs::write(folder.join("main.js"), version_probe(name, code)).unwrap();
}

fn mod_blocks(names: &[&str]) -> serde_json::Value {
    let block = |name: &&str| serde_json::json!({ "id": name, "type": "block", "content": { "mod": name } });
    serde_json::json!({ "id": "root", "type": "row", "children": names.iter().map(block).collect::<Vec<_>>() })
}

/// Returns whether the block of the mod `name` runs, and its error.
fn copy_state(
    view: &gpui::Entity<super::AppWindow>,
    cx: &mut gpui::VisualTestContext,
    name: &str,
) -> (bool, Option<String>) {
    view.update(cx, |this, _| {
        let copy = &this.copies[name];
        (copy.root.is_some(), copy.error.clone())
    })
}

/// Returns the errors of mods that `egregore-ui status` lists.
fn mod_errors(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext) -> Vec<String> {
    let status = view.update_in(cx, |this, window, cx| this.control(serde_json::json!({ "status": true }), window, cx));
    let errors: Vec<String> = serde_json::from_value(status["errors"].clone()).unwrap();
    errors.into_iter().filter(|error| error.starts_with("mod ")).collect()
}

const UNSUPPORTED: &str =
    "This mod needs version 2 of the mod API, and this window supports version 1. Update egregore to use it.";

#[test]
fn an_unsupported_mod_shows_what_it_needs_and_the_other_mods_run() {
    in_own_process("unsupported_mod_beside_others");
}

#[gpui::test]
fn unsupported_mod_beside_others(cx: &mut gpui::TestAppContext) {
    if !running_alone("unsupported_mod_beside_others") {
        return;
    }
    // Setup
    write_versioned_mod("newer", "first", Some(2));
    write_versioned_mod("current", "first", Some(1));

    // Execute
    let layout = mod_blocks(&["newer", "unnamed", "current"]);
    let (view, cx) = open_window(cx, "unnamed", &version_probe("unnamed", "first"), layout);
    cx.run_until_parked();

    // Assert
    assert_eq!(copy_state(&view, cx, "newer"), (false, Some(UNSUPPORTED.into())));
    assert_eq!(copy_state(&view, cx, "unnamed"), (true, None));
    assert_eq!(copy_state(&view, cx, "current"), (true, None));
    assert_eq!(crate::mods::shared("probe.newer"), None, "the unsupported mod runs no code");
    let line = format!("mod newer: {UNSUPPORTED}");
    assert_eq!(mod_errors(&view, cx).iter().filter(|error| **error == line).count(), 1);
}

#[test]
fn a_running_mod_that_becomes_unsupported_keeps_its_code_until_the_file_is_corrected() {
    in_own_process("running_mod_becomes_unsupported");
}

#[gpui::test]
fn running_mod_becomes_unsupported(cx: &mut gpui::TestAppContext) {
    if !running_alone("running_mod_becomes_unsupported") {
        return;
    }
    // Setup
    let layout = mod_blocks(&["probe"]);
    let (view, cx) = open_window(cx, "probe", &version_probe("probe", "first"), layout);
    cx.run_until_parked();
    let save = |cx: &mut gpui::VisualTestContext, code: &str, version: u32| {
        write_versioned_mod("probe", code, Some(version));
        if code == "broken" {
            std::fs::write(crate::mods::app_dir().join("mods/probe/main.js"), "export default class {").unwrap();
        }
        view.update_in(cx, |this, window, cx| {
            this.files_changed(vec!["mods/probe/mod.json".into(), "mods/probe/main.js".into()], window, cx);
        });
        cx.run_until_parked();
        let runs = view.update(cx, |this, _| this.copies["probe"].root.is_some());
        (runs, crate::mods::shared("probe.probe"), mod_errors(&view, cx))
    };

    // Execute
    let (broken_runs, broken_code, broken_errors) = save(cx, "broken", 1);
    let unsupported = save(cx, "second", 2);
    let saved_again = save(cx, "third version", 2);
    let corrected = save(cx, "corrected", 1);

    // Assert
    let first_still_runs = (true, Some("first".into()), vec![format!("mod probe: {UNSUPPORTED}")]);
    assert_eq!((broken_runs, broken_code, broken_errors.len()), (true, Some("first".into()), 1));
    assert_eq!(unsupported, first_still_runs);
    assert_eq!(saved_again, first_still_runs);
    assert_eq!(corrected, (true, Some("corrected".into()), Vec::new()));
}

#[test]
fn a_page_opened_by_name_is_the_one_that_the_window_supports() {
    in_own_process("page_open_skips_unsupported");
}

#[gpui::test]
fn page_open_skips_unsupported(cx: &mut gpui::TestAppContext) {
    if !running_alone("page_open_skips_unsupported") {
        return;
    }
    // Setup
    let folder = crate::mods::app_dir().join("mods/better-notes");
    std::fs::create_dir_all(&folder).unwrap();
    let manifest = r#"{"place":"none","api_version":2,"page":{"name":"Notes","icon":"i.svg","order":1}}"#;
    std::fs::write(folder.join("mod.json"), manifest).unwrap();
    std::fs::write(folder.join("main.js"), version_probe("better", "first")).unwrap();
    let (view, cx) = open_with_notes(cx, tab_block());

    // Execute
    let opened = script(&view, cx, "page.open", serde_json::json!({ "name": "Notes" }));
    cx.run_until_parked();

    // Assert
    let pane = opened["pane"].as_str().unwrap();
    view.update(cx, |this, _| assert_eq!(this.copies[pane].inst.name, "notes"));
}

#[test]
fn a_link_handler_of_an_unsupported_mod_reports_the_reason_and_does_not_run() {
    in_own_process("unsupported_link_handler");
}

#[gpui::test]
fn unsupported_link_handler(cx: &mut gpui::TestAppContext) {
    if !running_alone("unsupported_link_handler") {
        return;
    }
    // Setup
    let folder = crate::mods::app_dir().join("mods/opener");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("mod.json"), r#"{"api_version":2,"link_handlers":[{"kind":"url","pattern":"."}]}"#)
        .unwrap();
    let handler = r#"
import { setShared } from "herdr";
export function handleLink() { setShared("probe.opened", true); return "handled"; }
"#;
    std::fs::write(folder.join("link.js"), handler).unwrap();
    let (view, cx) = open_window(cx, "viewer", "export default () => null;", tab_block());

    // Execute
    view.update_in(cx, |this, window, cx| {
        let click =
            crate::links::Click { handlers: vec![("opener".into(), serde_json::json!("https://a.b"))], native: None };
        this.handle_link("main", "t1", &click, window, cx);
    });
    cx.run_until_parked();

    // Assert
    view.update(cx, |this, _| assert_eq!(this.link_errors["opener"], UNSUPPORTED));
    assert_eq!(crate::mods::shared("probe.opened"), None);
    assert!(mod_errors(&view, cx).contains(&format!("mod opener: {UNSUPPORTED}")));
}
