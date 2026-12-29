use super::ConfigPanel;
use crate::panels::Subject;
use gpui::{Entity, TestAppContext, VisualTestContext};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MACHINE: &str = "\
poll_interval_secs = 300

[aeon]
effort = \"high\" # raise for hard weeks
";

fn scratch(name: &str) -> PathBuf {
    let dir = crate::test_tmp().join(format!("egregore-ui-config-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), MACHINE).unwrap();
    dir
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    folder: &Path,
    machine: PathBuf,
) -> (Entity<ConfigPanel>, &'a mut VisualTestContext) {
    // The config watcher calls from its own thread.
    cx.executor().allow_parking();
    cx.update(gpui_base::init);
    let subject = Subject { name: "work".into(), folder: Ok(folder.to_owned()) };
    let (panel, cx) = cx.add_window_view(|window, cx| ConfigPanel::new(subject, Ok(machine), window, cx));
    until(&panel, cx, |panel| panel.files.is_some());
    (panel, cx)
}

/// Waits for the file watcher, which runs on a thread of its own.
fn until(panel: &Entity<ConfigPanel>, cx: &mut VisualTestContext, done: impl Fn(&ConfigPanel) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !panel.read_with(cx, |panel, _| done(panel)) {
        assert!(Instant::now() < deadline, "the panel never got there");
        std::thread::sleep(Duration::from_millis(20));
        cx.run_until_parked();
    }
}

fn shown(panel: &ConfigPanel, path: &Path, key: &str) -> Option<String> {
    Some(panel.field(path, key)?.1.text())
}

fn click(panel: &Entity<ConfigPanel>, cx: &mut VisualTestContext, path: &Path, key: &str) {
    panel.update_in(cx, |panel, window, cx| panel.toggle(path, key, window, cx));
}

#[gpui::test]
fn a_typed_value_is_saved_on_enter_and_keeps_the_comment(cx: &mut TestAppContext) {
    let machine = scratch("typed").join("config.toml");
    let (panel, cx) = open(cx, Path::new(""), machine.clone());

    click(&panel, cx, &machine, "aeon.effort");
    cx.run_until_parked();
    cx.simulate_keystrokes("end backspace backspace backspace backspace l o w enter");

    assert_eq!(std::fs::read_to_string(&machine).unwrap(), MACHINE.replace("\"high\"", "\"low\""));
    assert!(panel.read_with(cx, |panel, _| panel.open.is_none()));
    until(&panel, cx, |panel| shown(panel, &machine, "aeon.effort").as_deref() == Some("low"));
}

#[gpui::test]
fn a_refused_value_keeps_the_control_open_with_the_reason(cx: &mut TestAppContext) {
    let machine = scratch("refused").join("config.toml");
    let (panel, cx) = open(cx, Path::new(""), machine.clone());

    click(&panel, cx, &machine, "poll_interval_secs");
    panel.update(cx, |panel, cx| panel.save(Some("often"), cx));

    let error = panel.read_with(cx, |panel, _| panel.open.as_ref().unwrap().error.clone().unwrap());
    assert!(error.contains("integer"), "{error}");
    assert_eq!(std::fs::read_to_string(&machine).unwrap(), MACHINE);
}

#[gpui::test]
fn an_edit_outside_the_window_reaches_the_open_control(cx: &mut TestAppContext) {
    let machine = scratch("outside").join("config.toml");
    let (panel, cx) = open(cx, Path::new(""), machine.clone());
    click(&panel, cx, &machine, "aeon.effort");

    std::fs::write(&machine, MACHINE.replace("high", "medium")).unwrap();

    until(&panel, cx, |panel| shown(panel, &machine, "aeon.effort").as_deref() == Some("medium"));
    let typed = panel.read_with(cx, |panel, cx| {
        let (input, _) = panel.open.as_ref().unwrap().input.as_ref().unwrap();
        input.read(cx).value().to_string()
    });
    assert_eq!(typed, "medium");
}

#[gpui::test]
fn a_file_that_stops_loading_shows_why(cx: &mut TestAppContext) {
    let machine = scratch("broken").join("config.toml");
    let (panel, cx) = open(cx, Path::new(""), machine.clone());

    std::fs::write(&machine, "poll_interval_secs = \"often\"\n").unwrap();

    until(&panel, cx, |panel| matches!(&panel.files, Some(Err(error)) if error.contains("poll_interval_secs")));
}

#[gpui::test]
fn a_space_in_a_project_shows_the_manifest_above_the_machine_config(cx: &mut TestAppContext) {
    let dir = scratch("project");
    let manifest = dir.join("app/.agents/egregore.toml");
    std::fs::create_dir_all(dir.join("app/.git")).unwrap();
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(&manifest, "default_branch = \"trunk\"\n").unwrap();

    let (panel, cx) = open(cx, &dir.join("app"), dir.join("config.toml"));

    let files = panel.read_with(cx, |panel, _| {
        let files = panel.files.clone().unwrap().unwrap();
        files.into_iter().map(|settings| settings.path.file_name().unwrap().to_owned()).collect::<Vec<_>>()
    });
    assert_eq!(files, ["egregore.toml", "config.toml"]);
}

#[gpui::test]
fn a_space_on_another_machine_says_where_its_config_is(cx: &mut TestAppContext) {
    cx.update(gpui_base::init);
    let subject = Subject { name: "work".into(), folder: crate::configs::folder(Some("vps"), "/srv/app") };

    let (panel, cx) = cx.add_window_view(|window, cx| ConfigPanel::new(subject, Ok(PathBuf::new()), window, cx));

    let files = panel.read_with(cx, |panel, _| panel.files.clone());
    assert!(matches!(files, Some(Err(error)) if error.contains("vps")));
}

#[gpui::test]
fn a_setting_inherited_from_global_is_marked_and_a_reset_returns_to_it(cx: &mut TestAppContext) {
    // Setup
    // The panel finds a manifest under its canonical path, and macOS links `/var` to `/private/var`.
    let dir = std::fs::canonicalize(scratch("inherited")).unwrap();
    let machine = dir.join("config.toml");
    std::fs::write(&machine, format!("{MACHINE}\n[defaults.spec]\nenabled = true\n")).unwrap();
    let manifest = dir.join("app/.agents/egregore.toml");
    std::fs::create_dir_all(dir.join("app/.git")).unwrap();
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(&manifest, "default_branch = \"trunk\"\n").unwrap();
    let (panel, cx) = open(cx, &dir.join("app"), machine);
    let state = |panel: &ConfigPanel| {
        let (_, field) = panel.field(&manifest, "spec.enabled").unwrap();
        (field.text(), field.is_set(), field.is_inherited(), super::reset_label(field))
    };

    // Execute
    let inherited = panel.read_with(cx, |panel, _| state(panel));
    click(&panel, cx, &manifest, "spec.enabled");
    panel.update(cx, |panel, cx| panel.save(Some("false"), cx));
    until(&panel, cx, |panel| shown(panel, &manifest, "spec.enabled").as_deref() == Some("false"));
    let set = panel.read_with(cx, |panel, _| state(panel));
    click(&panel, cx, &manifest, "spec.enabled");
    panel.update(cx, |panel, cx| panel.save(None, cx));
    until(&panel, cx, |panel| shown(panel, &manifest, "spec.enabled").as_deref() == Some("true"));
    let reset = panel.read_with(cx, |panel, _| state(panel));

    // Assert
    assert_eq!(inherited, ("true".to_owned(), false, true, "Use Global's"));
    assert_eq!(set, ("false".to_owned(), true, false, "Use Global's"));
    assert_eq!(reset, inherited);
}
