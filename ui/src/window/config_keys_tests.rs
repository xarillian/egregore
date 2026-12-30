use crate::daemon::fake::FakeKeys;
use egregore_client::{KeyLoss, KeyNeed, KeyRow, KeySource, KeyState, PasswordManager};

/// The Keys page of the Config page, beside a daemon that holds keys.
struct KeysPage<'a> {
    page: ConfigPage<'a>,
    daemon: FakeDaemon,
}

fn key_row(name: &str, projects: &[&str], state: KeyState, source: Option<KeySource>) -> KeyRow {
    let needs = projects.iter().map(|project| KeyNeed { project: (*project).into(), loss: KeyLoss::Agents });
    let (source, unread) = if state == KeyState::Locked { (None, source) } else { (source, None) };
    KeyRow { name: name.into(), needs: needs.collect(), state, source, unread, overrides: Vec::new(), failure: None }
}

fn in_bitwarden() -> Option<KeySource> {
    Some(KeySource::Reference { manager: PasswordManager::Bitwarden, text: "bw://forgejo".into() })
}

fn locked_forgejo() -> Vec<KeyRow> {
    vec![key_row("FORGEJO_TOKEN", &["acme/app"], KeyState::Locked, in_bitwarden())]
}

fn serving(rows: Vec<KeyRow>) -> FakeDaemon {
    let mut daemon = FakeDaemon::default();
    daemon.answers().keys = Some(FakeKeys::new(rows));
    daemon.start();
    daemon
}

impl<'a> KeysPage<'a> {
    fn open(cx: &'a mut gpui::TestAppContext, rows: Vec<KeyRow>) -> Self {
        let daemon = serving(rows);
        let mut page = ConfigPage::open(cx, "app");
        page.go("global", "keys");
        Self { page, daemon }
    }

    fn keys<T>(&self, op: impl FnOnce(&mut FakeKeys) -> T) -> T {
        op(self.daemon.answers().keys.as_mut().unwrap())
    }

    #[track_caller]
    fn sees(&mut self, drawn: &str) {
        self.page.until(drawn, |page| page.bounds(drawn).is_some());
    }

    #[track_caller]
    fn sees_no(&mut self, drawn: &str) {
        self.page.until(&format!("no {drawn}"), |page| page.bounds(drawn).is_none());
    }

    /// Types one half of the password before the window learns that a read was refused, and the other half after it.
    #[track_caller]
    fn type_over_a_refused_read(&mut self) {
        self.page.cx.simulate_input("ses");
        self.keys(|keys| keys.unread = Some("the daemon is busy".into()));
        self.sees_no("key-FORGEJO_TOKEN");
        self.type_and_enter("ame");
    }

    #[track_caller]
    fn type_and_enter(&mut self, text: &str) {
        self.page.cx.simulate_input(text);
        self.page.cx.simulate_keystrokes("enter");
        self.page.cx.run_until_parked();
    }
}

/// Returns every file in the home of the window that holds `text`.
fn files_with(text: &str) -> Vec<std::path::PathBuf> {
    let (mut folders, mut found) = (vec![crate::mods::app_dir()], Vec::new());
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().map(Result::unwrap) {
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() && String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap()).contains(text) {
                found.push(entry.path());
            }
        }
    }
    found
}

/// Has the window log everything from now on to a file, and returns its path.
fn follow_log() -> std::path::PathBuf {
    let path = config_home().join("window.log");
    let file = std::sync::Mutex::new(std::fs::File::create(&path).unwrap());
    tracing_subscriber::fmt().with_env_filter("trace").with_writer(file).init();
    tracing::info!("the log is followed");
    path
}

fn logged(log: &std::path::Path) -> String {
    let lines = String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned();
    assert!(lines.contains("the log is followed"));
    lines
}

#[test]
fn each_key_shows_where_it_is_kept_who_needs_it_and_whether_it_is_missing() {
    with_a_config_page("keys_show");
}

#[gpui::test]
fn keys_show(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_show") {
        return;
    }
    // Setup
    let mut hidden = key_row("GH_TOKEN", &[], KeyState::Set, Some(KeySource::Environment));
    hidden.overrides = vec![KeySource::Keyring];
    let mut rows = vec![
        key_row("TYPESAFE_API_KEY", &["acme/app", "acme/web"], KeyState::Missing, None),
        key_row("GITLAB_TOKEN", &[], KeyState::Unneeded, None),
        hidden,
    ];
    rows.extend(locked_forgejo());

    // Execute
    let mut keys = KeysPage::open(cx, rows);

    // Assert
    let needed = "app, web";
    let note = "GH_TOKEN in the environment overrides this key.";
    for drawn in ["Jev", needed, "Forgejo", "bw://forgejo", "GitLab", "GitHub", "In the environment", note] {
        keys.sees(drawn);
    }
    for drawn in ["key-TYPESAFE_API_KEY-mark", "key-FORGEJO_TOKEN-mark", "place-global-mark"] {
        keys.sees(drawn);
    }
    for hidden in ["key-GITLAB_TOKEN-mark", "key-GH_TOKEN-mark", "key-TYPESAFE_API_KEY-remove", "savebar"] {
        keys.sees_no(hidden);
    }
    let [place, rows] = ["config-main", "keys"].map(|id| keys.page.bounds(id).unwrap());
    assert!(place.contains(&rows.origin) && rows.size.height > gpui::px(200.0), "{rows:?} in {place:?}");
}

#[test]
fn a_pasted_key_goes_to_the_daemon_can_be_undone_and_stays_nowhere_in_the_window() {
    with_a_config_page("keys_save");
}

#[gpui::test]
fn keys_save(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_save") {
        return;
    }
    // Setup
    let log = follow_log();
    let rows = vec![key_row("TYPESAFE_API_KEY", &["acme/app"], KeyState::Missing, None)];
    let mut keys = KeysPage::open(cx, rows);

    // Execute
    keys.page.press("key-TYPESAFE_API_KEY-change");
    keys.page.cx.write_to_clipboard(gpui::ClipboardItem::new_string("pasted-value".into()));
    keys.page.cx.simulate_keystrokes("secondary-v");
    keys.page.press("key-save");
    keys.sees("In the keyring");
    keys.sees_no("place-global-mark");
    keys.sees("Saved the Jev key");
    let saved = keys.keys(|keys| keys.saved.clone());
    let trees = keys.page.text();
    let has_changes = keys.page.bounds("savebar").is_some();
    keys.page.press("key-undo");
    keys.sees("key-TYPESAFE_API_KEY-mark");

    // Assert
    assert_eq!(saved, ["pasted-value"]);
    assert!(!has_changes, "a key is not a change of the config");
    assert!(!trees.contains("pasted-value"));
    assert!(!logged(&log).contains("pasted-value"));
    assert_eq!(files_with("pasted-value"), Vec::<std::path::PathBuf>::new());
    keys.sees_no("Saved the Jev key");
    keys.sees_no("key-text");
}

#[test]
fn a_key_that_the_daemon_refuses_stays_in_its_box_beside_the_reason_until_escape() {
    with_a_config_page("keys_refuse");
}

#[gpui::test]
fn keys_refuse(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_refuse") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, vec![key_row("GITLAB_TOKEN", &[], KeyState::Set, Some(KeySource::Keyring))]);
    keys.keys(|keys| keys.refusal = Some("the keyring is locked".into()));

    // Execute
    keys.page.press("key-GITLAB_TOKEN-change");
    keys.type_and_enter("typed-value");
    keys.sees("the keyring is locked");
    keys.sees("key-text");
    keys.page.cx.simulate_keystrokes("escape");

    // Assert
    keys.sees_no("key-text");
    keys.sees_no("the keyring is locked");
    keys.sees("In the keyring");
}

#[test]
fn a_removed_key_is_marked_and_its_removal_can_be_undone() {
    with_a_config_page("keys_remove");
}

#[gpui::test]
fn keys_remove(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_remove") {
        return;
    }
    // Setup
    let rows = vec![key_row("GITLAB_TOKEN", &["acme/app"], KeyState::Set, Some(KeySource::Keyring))];
    let mut keys = KeysPage::open(cx, rows);

    // Execute
    keys.page.press("key-GITLAB_TOKEN-remove");
    keys.sees("Removed the GitLab key");
    keys.sees("key-GITLAB_TOKEN-mark");
    keys.page.press("key-undo");

    // Assert
    keys.sees("In the keyring");
    keys.sees_no("key-GITLAB_TOKEN-mark");
}

#[test]
fn a_saved_reference_that_a_project_needs_asks_to_unlock_its_password_manager() {
    with_a_config_page("keys_reference");
}

#[gpui::test]
fn keys_reference(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_reference") {
        return;
    }
    // Setup
    let rows = ["acme/app", ""].map(|project| {
        let (name, projects) = if project.is_empty() { ("GITLAB_TOKEN", vec![]) } else { ("FORGEJO_TOKEN", vec![project]) };
        key_row(name, &projects, if projects.is_empty() { KeyState::Unneeded } else { KeyState::Missing }, None)
    });
    let mut keys = KeysPage::open(cx, rows.into());

    // Execute
    keys.page.press("key-GITLAB_TOKEN-change");
    keys.type_and_enter("bw://gitlab");
    keys.sees("bw://gitlab");
    let asks_for_unneeded = keys.page.bounds("unlock").is_some();
    keys.page.press("key-FORGEJO_TOKEN-change");
    keys.type_and_enter("bw://forgejo");
    keys.sees("unlock");
    keys.page.press("unlock-skip");

    // Assert
    assert!(!asks_for_unneeded);
    keys.sees_no("unlock");
    keys.sees("key-FORGEJO_TOKEN-unlock");
}

#[test]
fn a_locked_password_manager_takes_over_the_window_until_it_opens() {
    with_a_config_page("keys_unlock");
}

#[gpui::test]
fn keys_unlock(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_unlock") {
        return;
    }
    // Setup
    let log = follow_log();
    let mut keys = KeysPage::open(cx, locked_forgejo());

    // Execute
    keys.keys(|keys| keys.page.request = Some(PasswordManager::Bitwarden));
    keys.sees("app needs the Forgejo key.");
    keys.sees("If you skip, agents cannot work on app. You can unlock it later in Config, under Keys.");
    let covers = keys.page.bounds("unlock").unwrap();
    let window = keys.page.cx.update(|window, _| window.viewport_size());
    keys.page.cx.simulate_input("typed-");
    // The daemon's next reads leave what is typed alone.
    keys.keys(|keys| keys.row("FORGEJO_TOKEN").needs.push(KeyNeed { project: "acme/web".into(), loss: KeyLoss::Agents }));
    keys.sees("app and web need the Forgejo key.");
    keys.type_and_enter("wrong");
    keys.sees("Bitwarden did not accept this password.");
    keys.type_and_enter("sesame");
    keys.sees_no("unlock");

    // Assert
    assert_eq!((covers.origin, covers.size), (gpui::Point::default(), window));
    assert_eq!(keys.keys(|keys| keys.typed.clone()), ["typed-wrong", "sesame"]);
    keys.sees_no("key-FORGEJO_TOKEN-mark");
    keys.sees_no("place-global-mark");
    for typed in ["typed-wrong", "sesame"] {
        assert!(!keys.page.text().contains(typed));
        assert!(!logged(&log).contains(typed));
        assert_eq!(files_with(typed), Vec::<std::path::PathBuf>::new());
    }
}

#[test]
fn the_request_of_the_start_keeps_what_is_typed_while_the_daemon_refuses_to_show_its_keys() {
    with_a_config_page("keys_unread_at_start");
}

#[gpui::test]
fn keys_unread_at_start(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_unread_at_start") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.keys(|keys| keys.page.request = Some(PasswordManager::Bitwarden));
    keys.sees("unlock-text");

    // Execute
    keys.type_over_a_refused_read();

    // Assert
    keys.sees_no("unlock");
    assert_eq!(keys.keys(|keys| keys.typed.clone()), ["sesame"]);
}

#[test]
fn the_request_of_the_page_keeps_what_is_typed_while_the_daemon_refuses_to_show_its_keys() {
    with_a_config_page("keys_unread_in_page");
}

#[gpui::test]
fn keys_unread_in_page(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_unread_in_page") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.page.press("key-FORGEJO_TOKEN-unlock");
    keys.sees("unlock-text");

    // Execute
    keys.type_over_a_refused_read();

    // Assert
    keys.sees_no("unlock");
    assert_eq!(keys.keys(|keys| keys.typed.clone()), ["sesame"]);
}

#[test]
fn a_skip_closes_the_request_while_the_daemon_refuses_it_and_the_next_read_asks_again() {
    with_a_config_page("keys_skip_unread");
}

#[gpui::test]
fn keys_skip_unread(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_skip_unread") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.keys(|keys| keys.page.request = Some(PasswordManager::Bitwarden));
    keys.sees("unlock");
    keys.keys(|keys| keys.unread = Some("the daemon is busy".into()));
    keys.sees_no("key-FORGEJO_TOKEN");

    // Execute
    keys.page.press("unlock-skip");
    let is_open = keys.page.bounds("unlock").is_some();
    // The skip goes to the daemon on another thread, and a readable daemon would accept it.
    keys.page.until("a refused skip", |_| keys.daemon.answers().keys.as_ref().unwrap().refused_skips == 1);
    keys.keys(|keys| keys.unread = None);

    // Assert
    assert!(!is_open);
    keys.sees("unlock");
}

#[test]
fn the_request_closes_when_the_daemon_stops() {
    with_a_config_page("keys_stopped");
}

#[gpui::test]
fn keys_stopped(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_stopped") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.keys(|keys| keys.page.request = Some(PasswordManager::Bitwarden));
    keys.sees("unlock");

    // Execute
    keys.daemon.stop();

    // Assert
    keys.sees_no("unlock");
}

#[test]
fn a_pane_that_is_focused_behind_the_request_gets_the_keyboard_only_once_the_request_closes() {
    with_a_config_page("keys_behind");
}

#[gpui::test]
fn keys_behind(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_behind") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.page.run("pane.focus", serde_json::json!({ "terminal": "t1" }));
    let pane = keys.page.view.update(keys.page.cx, |this, cx| {
        let term = this.terms.values().find(|term| term.address == "t1").unwrap();
        term.view.read(cx).focus_target(cx)
    });
    keys.keys(|keys| keys.page.request = Some(PasswordManager::Bitwarden));
    keys.sees("unlock-text");

    // Execute
    keys.page.cx.update(|window, cx| pane.focus(window, cx));
    keys.page.cx.run_until_parked();
    let had_keyboard = keys.page.cx.update(|window, _| pane.is_focused(window));
    keys.page.cx.simulate_keystrokes("s e s a m e enter");
    keys.sees_no("unlock");
    let has_keyboard = keys.page.cx.update(|window, _| pane.is_focused(window));

    // Assert
    assert!(!had_keyboard);
    assert_eq!(keys.keys(|keys| keys.typed.clone()), ["sesame"]);
    assert!(has_keyboard);
}

#[test]
fn a_skipped_key_stays_marked_and_its_button_unlocks_it() {
    with_a_config_page("keys_skip");
}

#[gpui::test]
fn keys_skip(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_skip") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.keys(|keys| keys.page.request = Some(PasswordManager::Bitwarden));

    // Execute
    keys.page.press("unlock-skip");
    keys.sees_no("unlock");
    keys.sees("key-FORGEJO_TOKEN-mark");
    let is_waiting = keys.keys(|keys| keys.page.request.is_some());
    keys.page.press("key-FORGEJO_TOKEN-unlock");
    keys.sees("unlock");
    keys.type_and_enter("sesame");

    // Assert
    assert!(!is_waiting, "the start goes on");
    keys.sees_no("unlock");
    keys.sees_no("key-FORGEJO_TOKEN-mark");
    keys.sees_no("key-FORGEJO_TOKEN-unlock");
}

#[test]
fn the_rows_and_a_half_typed_key_leave_with_their_page_and_only_the_rows_come_back() {
    with_a_config_page("keys_leave");
}

#[gpui::test]
fn keys_leave(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_leave") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.sees("key-FORGEJO_TOKEN");

    // Execute
    keys.page.press("key-FORGEJO_TOKEN-change");
    keys.page.cx.simulate_input("half");
    keys.page.go("global", "sandbox");
    keys.sees_no("key-FORGEJO_TOKEN");
    keys.page.go("global", "keys");
    keys.sees("key-FORGEJO_TOKEN-change");
    let kept_form = keys.page.bounds("key-text").is_some();
    let restarted = keys.page.view.update_in(keys.page.cx, |this, window, cx| this.restart_mods(window, cx));
    keys.page.go("global", "keys");

    // Assert
    assert!(!kept_form);
    assert!(restarted);
    keys.sees("key-FORGEJO_TOKEN");
}

#[test]
fn without_a_daemon_the_page_says_that_egregore_is_not_running() {
    with_a_config_page("keys_without_daemon");
}

#[gpui::test]
fn keys_without_daemon(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_without_daemon") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.sees("place-global-mark");

    // Execute
    keys.daemon.stop();

    // Assert
    keys.sees("egregore is not running, so its keys cannot be shown.");
    keys.sees_no("place-global-mark");
}

/// Draws the keys inside an element that hears every key, and shares what it hears.
const KEY_PROBE: &str = r#"
    import { View, div } from "gpui-kit";
    import { keys_page } from "egregore-ui";
    import { setShared } from "herdr";
    export default class Probe extends View {
      init(_window, cx) {
        this.heard = [];
        this.handle = cx.focus_handle();
        this.handle.focus();
      }
      hear(e) {
        this.heard.push(e.key);
        setShared("probe.heard", this.heard);
      }
      render() {
        return div().id("probe").size_full().track_focus(this.handle)
          .on_key_down(e => this.hear(e)).on_key_up(e => this.hear(e)).child(keys_page());
      }
    }"#;

#[test]
fn a_mod_hears_no_key_that_is_typed_in_the_page_or_in_the_request() {
    with_a_runtime_dir("keys_unheard");
}

#[gpui::test]
fn keys_unheard(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_unheard") {
        return;
    }
    // Setup
    let daemon = serving(locked_forgejo());
    let heard = || crate::mods::shared("probe.heard").unwrap_or_default().to_string();
    let (view, cx) = open_window(cx, "key-probe", KEY_PROBE, serde_json::json!({ "id": "main", "type": "block", "content": { "mod": "key-probe" } }));
    let mut keys = KeysPage { page: ConfigPage { view, cx }, daemon };
    keys.sees("key-FORGEJO_TOKEN-change");
    keys.page.press("probe");
    keys.page.cx.simulate_keystrokes("a");
    let before = heard();

    // Execute
    keys.page.press("key-FORGEJO_TOKEN-change");
    keys.page.cx.simulate_input("xyz");
    keys.page.cx.simulate_keystrokes("escape");
    keys.keys(|keys| keys.page.request = Some(PasswordManager::Bitwarden));
    keys.sees("unlock-text");
    keys.page.cx.simulate_input("xyz");
    // Another command moves the keyboard behind the request, which takes it back.
    let window = keys.page.view.clone();
    keys.page.cx.update(|gpui, cx| window.read(cx).focus.clone().focus(gpui, cx));
    keys.page.cx.simulate_keystrokes("q tab tab tab");
    keys.type_and_enter("w");
    keys.sees("Bitwarden did not accept this password.");

    // Assert
    assert!(before.contains('a'), "the probe hears keys: {before}");
    assert_eq!(heard(), before);
    assert_eq!(keys.keys(|keys| keys.typed.clone()), ["xyzqw"]);
}

#[test]
fn a_command_that_focuses_a_pane_behind_the_request_takes_no_key_of_the_password() {
    with_a_config_page("keys_pane");
}

#[gpui::test]
fn keys_pane(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_pane") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.keys(|keys| keys.page.request = Some(PasswordManager::Bitwarden));
    keys.sees("unlock-text");
    keys.page.cx.simulate_input("ses");

    // Execute
    keys.page.run("pane.focus", serde_json::json!({ "terminal": "t1" }));
    keys.page.cx.simulate_keystrokes("a m e enter");
    keys.sees_no("unlock");

    // Assert
    assert_eq!(keys.keys(|keys| keys.typed.clone()), ["sesame"]);
}

#[test]
fn a_dialog_that_opens_behind_the_request_takes_no_key_of_the_password_and_gets_the_keyboard_afterwards() {
    with_a_config_page("keys_dialog");
}

#[gpui::test]
fn keys_dialog(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_dialog") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.keys(|keys| keys.page.request = Some(PasswordManager::Bitwarden));
    keys.sees("unlock-text");
    keys.page.cx.simulate_input("ses");

    // Execute
    let dialog = serde_json::json!({ "kind": "dialog", "mod": "blank" });
    keys.page.view.update_in(keys.page.cx, |this, window, cx| this.open_overlay("dialog".into(), dialog, window, cx));
    // `simulate_input` starts with an empty key, which would bring the keyboard back before the first letter.
    keys.page.cx.simulate_keystrokes("a");
    keys.page.view.update_in(keys.page.cx, |this, window, cx| this.restart_mods(window, cx));
    keys.page.cx.simulate_keystrokes("m e enter");
    keys.sees_no("unlock");
    let dialog_has_keys = keys.page.view.update_in(keys.page.cx, |this, window, cx| {
        this.overlays.iter().any(|overlay| overlay.id == "dialog" && overlay.focus.contains_focused(window, cx))
    });

    // Assert
    assert_eq!(keys.keys(|keys| keys.typed.clone()), ["sesame"]);
    assert!(dialog_has_keys);
}

#[test]
fn paste_from_the_menu_reaches_the_box_of_the_request() {
    with_a_config_page("keys_paste");
}

#[gpui::test]
fn keys_paste(cx: &mut gpui::TestAppContext) {
    if !running_alone("keys_paste") {
        return;
    }
    // Setup
    let mut keys = KeysPage::open(cx, locked_forgejo());
    keys.keys(|keys| keys.page.request = Some(PasswordManager::Bitwarden));
    keys.sees("unlock");

    // Execute
    keys.page.cx.write_to_clipboard(gpui::ClipboardItem::new_string("sesame".into()));
    keys.page.cx.dispatch_action(herdr_shell::action::ShellAction::new("terminal.paste"));
    keys.page.cx.simulate_keystrokes("enter");

    // Assert
    keys.sees_no("unlock");
    assert_eq!(keys.keys(|keys| keys.typed.clone()), ["sesame"]);
}
