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
        import { resolvedConfig } from "egregore";
        import { setShared, spaces } from "herdr";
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
        this.new_space("", Some(app.to_str().unwrap().into()), None, super::Program { argv: None, task: None }, None, super::TabSelection::Select, window)
            .unwrap();
        this.publish(cx);
    });
    let until = |cx: &mut gpui::VisualTestContext, pointer: &str, wanted: serde_json::Value| {
        wait_for(cx, &format!("{pointer} to be {wanted}"), || {
            crate::mods::shared("probe.config").filter(|read| read.pointer(pointer) == Some(&wanted))
        })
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
