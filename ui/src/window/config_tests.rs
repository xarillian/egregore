const PROJECT_CONFIG: &str = "poll_interval_secs = 300\n\n[aeon]\neffort = \"high\"\n\n[defaults.spec]\nenabled = true\n";

/// Runs `name` alone, with a machine config that lists the project in `app`.
fn with_a_project(name: &str) {
    let dir = crate::test_tmp().join(format!("egregore-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("egregore")).unwrap();
    std::fs::create_dir_all(dir.join("app/.git")).unwrap();
    std::fs::create_dir_all(dir.join("app/.agents")).unwrap();
    std::fs::write(dir.join("app/.agents/egregore.toml"), "default_branch = \"trunk\"\n").unwrap();
    std::fs::write(dir.join("egregore/config.toml"), PROJECT_CONFIG).unwrap();
    in_own_process_with(name, &[("XDG_CONFIG_HOME", dir.to_str().unwrap())]);
    let _ = std::fs::remove_dir_all(&dir);
}

fn config_home() -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").unwrap().into()
}

#[test]
fn a_mod_reads_a_spaces_config_and_each_change_to_it() {
    with_a_project("mod_reads_config");
}

#[gpui::test]
fn mod_reads_config(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_reads_config") {
        return;
    }
    let main = r#"
        import { View, div } from "gpui-kit";
        import { resolvedConfig, setShared, spaces } from "herdr";
        export default class Probe extends View {
          render() {
            const space = spaces()[0];
            if (space) setShared("probe.config", { kind: space.kind, ...resolvedConfig(space.id) });
            return div();
          }
        }"#;
    let layout = json!({ "id": "main", "type": "block", "content": { "mod": "config-probe" } });
    let (view, cx) = open_window(cx, "config-probe", main, layout);
    // The config watcher calls from its own thread.
    cx.executor().allow_parking();
    let app = config_home().join("app");
    view.update_in(cx, |this, window, cx| {
        this.core = crate::hc::answering(|_, _| json!({ "address": "t1" }));
        this.documents.get_mut("").unwrap().available = true;
        this.new_space("", Some(app.to_str().unwrap().into()), None, super::Program::Alone(vec!["sh".into()]), None, true, window)
            .unwrap();
        this.publish(cx);
    });
    let until = |cx: &mut gpui::VisualTestContext, pointer: &str, wanted: serde_json::Value| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let read = crate::mods::shared("probe.config").unwrap_or_default();
            if read.pointer(pointer) == Some(&wanted) {
                return read;
            }
            assert!(std::time::Instant::now() < deadline, "{pointer} is not {wanted}: {read}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };

    let first = until(cx, "/machine/settings/aeon.effort", json!("high"));
    let changed = PROJECT_CONFIG.replace("high", "low");
    std::fs::write(config_home().join("egregore/config.toml"), changed).unwrap();
    let second = until(cx, "/machine/settings/aeon.effort", json!("low"));

    assert_eq!(first["kind"], "egregore-project");
    assert_eq!(first["manifest"]["settings"]["default_branch"], "trunk");
    let sources = ["default_branch", "spec.enabled", "spec.dir"].map(|key| first["manifest"]["sources"][key].clone());
    assert_eq!(sources, ["file", "defaults", "egregore"]);
    assert_eq!(second["error"], serde_json::Value::Null);
}

#[test]
fn the_config_command_opens_the_panel_and_closes_it_again() {
    with_a_project("config_command");
}

#[gpui::test]
fn config_command(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_command") {
        return;
    }
    let layout = serde_json::json!({ "id": "main", "type": "block", "content": { "mod": "config-probe" } });
    let (view, cx) = open_window(cx, "config-probe", "export default () => null;", layout);
    // The config watcher calls from its own thread.
    cx.executor().allow_parking();
    let press = |cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |this, window, cx| {
            this.run("app.config", serde_json::json!({}), window, cx);
            this.copies.get("overlay:config").map(|copy| copy.panel.is_some())
        })
    };

    let opened = press(cx);
    let closed = press(cx);

    assert_eq!((opened, closed), (Some(true), None));
}

#[test]
fn a_tab_shows_a_panel_by_name() {
    with_a_project("panel_tab");
}

#[gpui::test]
fn panel_tab(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("panel_tab") {
        return;
    }
    let layout = json!({ "id": "main", "type": "block", "content": { "tab": "active" } });
    let (view, cx) = open_window(cx, "config-probe", "export default () => null;", layout);
    // The config watcher calls from its own thread.
    cx.executor().allow_parking();
    let shown = view.update_in(cx, |this, window, cx| {
        this.core = crate::hc::answering(|_, _| json!({ "address": "t1" }));
        this.documents.get_mut("").unwrap().available = true;
        let program = super::Program::Alone(vec!["sh".into()]);
        this.new_space("", Some("/work".into()), None, program, None, true, window).unwrap();

        let tab = this.new_mod_tab(None, "", crate::panels::CONFIG.into(), json!({}), true).unwrap();
        this.sync(window, cx);

        this.copies.get(tab["pane"].as_str().unwrap()).is_some_and(|copy| copy.panel.is_some())
    });

    assert!(shown);
}
