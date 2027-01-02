//! Shipped JS descriptions and native rendering regressions.
use super::*;
use gpui::TestAppContext;
use herdr_shell::{ShellRuntime, plugin::DescriptionSession, policy::Policy};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

#[gpui::test]
fn mod_text_selection_stays_in_its_shell_root(cx: &mut TestAppContext) {
    use gpui::*;
    use gpui_base::{SelectableText, TextSelection, TextView, TextViewState};
    use herdr_shell::ShellRoot;

    struct Column {
        texts: Vec<Entity<TextViewState>>,
        label: &'static str,
    }
    impl Render for Column {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex()
                .flex_col()
                .size_full()
                .gap(px(20.))
                .children(self.texts.iter().map(|text| TextView::new(text).scrollable(false).selectable(true)))
                .child(SelectableText::new("plain", format!("{} plain text", self.label)).document_order(u64::MAX))
        }
    }
    struct Columns {
        roots: Vec<Entity<ShellRoot>>,
    }
    impl Render for Columns {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex()
                .size_full()
                .children(self.roots.iter().map(|root| div().w(px(240.)).h_full().child(root.clone())))
        }
    }
    cx.update(herdr_shell::init);
    let mut texts = Vec::new();
    let (_, cx) = cx.add_window_view(|window, cx| {
        let roots = ["LEFT", "CENTER", "RIGHT"]
            .into_iter()
            .map(|label| {
                let blocks = ["first", "middle", "second"]
                    .into_iter()
                    .map(|block| cx.new(|cx| TextViewState::markdown(&format!("{label} {block} block"), cx)))
                    .collect::<Vec<_>>();
                texts.push(blocks.clone());
                let content = cx.new(|_| Column { texts: blocks, label }).into();
                cx.new(|cx| ShellRoot::new(content, window, cx))
            })
            .collect();
        Columns { roots }
    });
    cx.run_until_parked();
    let bounds = |column: usize, block: usize, cx: &mut VisualTestContext| {
        texts[column][block].read_with(cx, |text, _| text.bounds())
    };
    let start = bounds(1, 0, cx).origin + point(px(1.), px(10.));
    let inside = bounds(1, 2, cx);
    let neighbor = bounds(2, 2, cx);
    for end in [
        point(inside.right() - px(1.), inside.top() + px(10.)),
        point(neighbor.right() - px(1.), neighbor.top() + px(10.)),
        point(px(900.), px(400.)),
        point(px(-20.), px(400.)),
    ] {
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        let copied = cx.update(|window, cx| TextSelection::selected_text(window, cx));
        assert!(copied.contains("CENTER first block"), "{copied:?}");
        assert!(copied.contains("CENTER middle block"), "end {end:?}: {copied:?}");
        assert!(copied.contains("CENTER second block"), "end {end:?}: {copied:?}");
        assert!(!copied.contains("LEFT") && !copied.contains("RIGHT"), "{copied:?}");
        if end.y == px(400.) {
            assert!(copied.contains("CENTER plain text"), "{copied:?}");
        }
        cx.simulate_mouse_move(neighbor.center(), None, Modifiers::default());
        assert_eq!(cx.update(|window, cx| TextSelection::selected_text(window, cx)), copied);
    }
}

struct Staged(PathBuf);
impl Staged {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = crate::test_tmp().join(format!(
            "herdr-render-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        let staged = Self(path);
        for (folder, files) in [("mods", DEFAULT_MODS), ("frame", FRAME_MODS)] {
            for (name, bytes) in files {
                let path = staged.0.join(folder).join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, bytes).unwrap();
            }
        }
        staged
    }
    fn entries(&self) -> Vec<String> {
        let mut entries = Vec::new();
        for folder in ["mods", "frame"] {
            for entry in std::fs::read_dir(self.0.join(folder)).unwrap() {
                let entry = entry.unwrap();
                assert!(entry.path().join("main.js").is_file(), "missing main.js: {:?}", entry.path());
                entries.push(format!("{folder}/{}", entry.file_name().to_str().unwrap()));
            }
        }
        entries.sort();
        entries
    }
    fn wrapper(&self, entry: &str, setup: &str) -> PathBuf {
        let dir = self.0.clone();
        std::fs::write(dir.join("main.js"), format!(
            "import Real from './{entry}/main.js'; export default class Scenario extends Real {{ init(props, cx) {{ super.init(props, cx); {setup} }} }}"
        )).unwrap();
        dir
    }
}
impl Drop for Staged {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[derive(Default)]
struct Calls {
    unexpected: Vec<String>,
    effects: Vec<(String, Vec<Value>)>,
    shared: BTreeMap<String, Value>,
}

fn updates() -> Value {
    let mut updates = crate::core_bin::updates();
    updates["core"]["version"] = json!("0.1.5");
    updates
}

fn fixture(populated: bool, props: Value, update: Value) -> BTreeMap<String, Value> {
    let program = json!({"key":"pi", "name":"Pi", "icon":null, "tint":true, "tile":"#334455", "color":"#aabbcc", "shell":false, "agent":true});
    let mut values = BTreeMap::from([
        ("props".into(), props),
        ("checking".into(), json!(false)),
        ("machines".into(), json!([{ "name": null, "layout": "ready" }])),
        ("spaces".into(), json!([])), ("agents".into(), json!([])), ("pages".into(), json!([])), ("terminals".into(), json!([])), ("terminalRows".into(), Value::Null), ("panes".into(), json!([])), ("focused".into(), Value::Null),
        ("layout".into(), serde_json::from_str(include_str!("../../defaults/layouts/main.json")).unwrap()),
        ("layoutOptions".into(), json!({})),
        ("layouts".into(), json!(crate::window::shipped_layouts())),
        ("theme".into(), serde_json::to_value(&*crate::settings::theme()).unwrap()),
        ("settings".into(), serde_json::to_value(crate::settings::Settings::default()).unwrap()),
        ("themes".into(), json!([{"name":"graphite", "colors": &*crate::settings::theme()}])),  ("fonts".into(), json!(["Monospace", "Sans"])),
        ("updates".into(), update),
        ("window".into(), json!({"platform":"linux","titlebar":"none","buttons":true,"maximized":false,"fullscreen":false,"active":true,"visible":true})),
        ("placement".into(), Value::Null),
        ("home".into(), json!("/fixture")), ("appHome".into(), json!("/fixture/app")),
        ("keys".into(), Value::Array(serde_json::from_str::<BTreeMap<String, BTreeMap<String, String>>>(include_str!("../../defaults/keys.json")).unwrap().into_iter().flat_map(|(section, bindings)| bindings.into_iter().map(move |(keys, action)| json!({"section":section,"keys":keys,"action":action}))).collect())),
        ("commands".into(), Value::Array(crate::commands::COMMANDS.iter().map(|c| json!({"name":c.name,"about":c.about,"args":c.args.iter().map(|a| json!({"name":a.name,"required":a.required})).collect::<Vec<_>>()})).collect())),
    ]);
    if populated {
        values.insert("spaces".into(), json!([
            {"id":"s1","index":1,"name":"Local","folder":"/fixture/project","machine":null,"branch":"main","active":true,"status":"working","tabs":[{"id":"tab1","index":1,"name":"Build","active":true,"status":"working","panes":1,"zoomed":false,"settled":false,"settled_at":null,"changed_at":1700000000000i64,"working_since":1700000000000i64}]},
            {"id":"s2","index":2,"name":"Remote","folder":"/remote/project","machine":"remote","branch":null,"active":false,"status":"done","tabs":[{"id":"tab2","index":1,"name":"Done","active":true,"status":"done","panes":1,"zoomed":false,"settled":false,"settled_at":null,"changed_at":null,"working_since":null}]}
        ]));
        values.insert("panes".into(), json!([{"pane":"p1","terminal":"t1","tab":"tab1","title":"Build","cwd":"/fixture/project","branch":"main","status":"working","app":"pi","program":program,"focused":true,"zoomed":false}, {"pane":"p2","terminal":"t2","tab":"tab2","title":"Remote task","cwd":"/remote/project","branch":null,"status":"done","app":"pi","program":program,"focused":false,"zoomed":false}]));
        values.insert("terminals".into(), json!([{"address":"t1","name":"Build","title":"Build","argv":["pi"],"parent":null,"labels":{},"state":"running","status":"working","report":{"app":"pi"},"program":program,"cwd":"/fixture/project"}, {"address":"t2","name":"Remote task","title":"Remote task","argv":["pi"],"parent":null,"labels":{},"state":"running","status":"done","report":{"app":"pi"},"program":program,"cwd":"/remote/project"}]));
        values.insert("agents".into(), json!([{"address":"t1","pane":"p1","space":"s1","space_name":"Local","tab":"tab1","tab_index":1,"tab_name":"Build","status":"working","app":"pi","program":program,"title":"Build","seq":1,"focused":true}, {"address":"t2","pane":"p2","space":"s2","space_name":"Remote","tab":"tab2","tab_index":1,"tab_name":"Done","status":"done","app":"pi","program":program,"title":"Remote task","seq":2,"focused":false}]));
        values.insert(
            "focused".into(),
            json!({"space":"s1","tab":"tab1","pane":"p1","terminal":"t1","agent":"t1","shown":null,"cwd":"/fixture/project"}),
        );
    }
    values
}

/// One held answer of the thread `title`, as `waitingAnswers()` gives it.
fn held_row(id: u32, action: &str, choice: Option<&str>, state: &str, title: &str) -> Value {
    let reason = (state == "not_applied").then_some("The daemon stopped before it applied this.");
    json!({ "id": id.to_string(), "thread": "thr-1", "title": title, "attachment": null, "action": action,
            "choice": choice, "text": "", "state": state, "reason": reason, "undo_until": 0, "undo_ms": 8000 })
}

/// 2100-01-01T00:00:00Z in milliseconds, so that no limit or cooldown has ended.
const ENDS: u64 = 4_102_444_800_000;

/// Claude Code in cooldown with two limits, Antigravity with a limit for one group, and pi with only tokens.
fn usage_of_harnesses() -> Value {
    let limit = |window: &str, group: Option<&str>, used: u32, resets_at: Option<u64>| json!({ "window": window, "group": group, "used": used, "resets_at": resets_at });
    let tokens =
        |role: &str, archon: Option<&str>, output: u64| json!({ "role": role, "archon": archon, "output": output });
    json!([
        { "id": "claude", "limits": [limit("five_hour", None, 23, Some(ENDS)), limit("week", None, 62, None)],
          "cooldowns": [{ "model": null, "until": ENDS }, { "model": "fable", "until": ENDS }],
          "tokens": [tokens("spec", None, 0), tokens("archon", Some("herald"), 41_000)] },
        { "id": "antigravity", "limits": [limit("week", Some("Gemini Models"), 40, None)], "cooldowns": [],
          "tokens": [] },
        { "id": "pi", "limits": [], "cooldowns": [], "tokens": [tokens("other", None, 772)] },
    ])
}

/// What `daemon()` gives while the daemon runs.
fn daemon_read(polling: &str, stopping: u32, change: &Value) -> Value {
    json!({ "running": true, "error": null, "polling": polling, "stopping": stopping, "stopped": 0, "change": change })
}

/// This computer without a config file, and a project without one.
fn default_places() -> Value {
    use egregore_config::places::{Listing, MachineFiles, Texts, places};
    let absent = |name: &str| std::path::Path::new("/nonexistent").join(name);
    let machine = MachineFiles { config: absent("config.toml"), home: absent("home") };
    let mut found = serde_json::to_value(places(&machine, &Texts::default(), Listing::Fresh).unwrap()).unwrap();
    let mut project = found[0].clone();
    project["project"] = json!("acme/app");
    project["root"] = json!("/nonexistent/app");
    found.as_array_mut().unwrap().push(project);
    found
}

/// The `egregore` module of the shipped mods: the fixture's pages, its `daemon` or else one that polls, three
/// harnesses in use, an answer of each kind that it holds, and the fixture's `inbox_threads`, or else none.
fn egregore_module(values: &BTreeMap<String, Value>) -> HostModule {
    let pages = values["pages"].clone();
    let daemon = values.get("daemon").cloned().unwrap_or_else(|| daemon_read("polling", 0, &Value::Null));
    let archons = values
        .get("archon_activity")
        .cloned()
        .unwrap_or_else(|| json!({ "running": true, "error": null, "archons": [], "changes": [] }));
    let issue_changes =
        json!({ "running": true, "error": null, "changes": values.get("issue_changes").unwrap_or(&json!([])) });
    let pull_request_changes =
        json!({ "running": true, "error": null, "changes": values.get("pull_request_changes").unwrap_or(&json!([])) });
    let threads = values.get("inbox_threads").cloned().unwrap_or_else(|| json!([]));
    let inbox = json!({ "running": true, "error": null, "threads": threads.clone() });
    let issue = json!({
        "id": "acme/app#7", "project": "acme/app", "issue": "#7", "unique_key": true, "title": "Load the manifest", "step": "queued",
        "conditions": [], "labels": [], "url": "https://github.com/acme/app/issues/7",
        "actions": ["start", "hold", "removeFromQueue"],
    });
    let module = HostModule::new("egregore")
        .function("inbox", move |_| Ok(to_host(&inbox)))
        .function("thread", move |arguments| {
            let id = arguments.string(0)?;
            let thread = threads.as_array().and_then(|threads| threads.iter().find(|thread| thread["id"] == id));
            Ok(to_host(&json!({ "running": true, "error": null, "thread": thread })))
        })
        .function("work", move |_| Ok(to_host(&json!({ "running": true, "error": null, "issues": [issue] }))))
        .function("workItem", |_| Ok(to_host(&json!({ "running": true, "error": null, "item": null }))))
        .function("graph", |_| Ok(to_host(&json!({ "running": true, "error": null, "graph": null }))))
        .component("Terminal", super::embedded_terminals::terminal_component(0))
        .function("mergedPullRequests", |_| {
            Ok(to_host(&json!({ "running": true, "error": null, "pull_requests": [] })))
        })
        .function("workForOperator", |_| Ok(to_host(&json!({ "running": true, "error": null, "work": [] }))))
        .function("issueChanges", move |_| Ok(to_host(&issue_changes)))
        .function("pullRequestChanges", move |_| Ok(to_host(&pull_request_changes)))
        .function("mentionNames", |_| Ok(to_host(&json!({ "running": true, "error": null, "names": [] }))))
        .function("setPageCount", |_| Ok(HostValue::Null))
        .function("setFloatClearance", |_| Ok(HostValue::Null))
        .function("pages", move |_| Ok(to_host(&pages)))
        .function("daemon", move |_| Ok(to_host(&daemon)))
        .function("archons", move |_| Ok(to_host(&archons)))
        .async_function("wakeArchon", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("openArchonTerminal", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("messageArchon", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("dismissMail", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .function("prompts", |_| Ok(to_host(&crate::configs::prompts())))
        .function("message", |a| message(&a))
        .function("configRevision", |_| Ok(to_host(&json!(1))))
        .function("needsKey", |_| Ok(HostValue::Bool(true)))
        .function("configPlaces", |_| Ok(to_host(&json!({ "places": default_places(), "error": null }))))
        .async_function("projectAt", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("queueChoices", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("countPassingFilter", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("previewConfig", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("saveConfig", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .function("usage", |_| {
            Ok(to_host(&json!({ "running": true, "error": null, "harnesses": usage_of_harnesses() })))
        })
        .function("waitingAnswers", |_| {
            let answers = [
                held_row(1, "reply", None, "waiting", "Forks or clones?"),
                held_row(2, "approve", None, "waiting", "Add a dependency?"),
                held_row(3, "refuse", None, "not_applied", "Drop the cache?"),
                held_row(4, "revise", None, "waiting", "Spec for #7"),
                held_row(5, "ack", None, "waiting", "Disk is full"),
                held_row(6, "choice", Some("Clones"), "waiting", "Which one?"),
                held_row(7, "dismiss", None, "applied", "Old news"),
                held_row(8, "upvote", None, "applied", "Good news"),
                held_row(9, "reply", None, "not_applied", "Late reply"),
                held_row(10, "reminder", Some("tomorrow_morning"), "applied", "Which cache?"),
            ];
            Ok(to_host(&json!({ "running": true, "error": null, "answers": answers })))
        })
        .async_function("reply", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("answer", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("react", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("removeReaction", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("remind", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("removeReminder", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("reactToWork", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("removeWorkReaction", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("recordEngagement", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("start", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("pause", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("resume", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("hold", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("release", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("addToQueue", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("removeFromQueue", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("bringBackRemoved", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("approvePullRequest", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("sendBackPullRequest", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("issuesOutsideQueue", |_| {
            let found = json!([{ "id": "acme/app#9", "project": "acme/app", "issue": "#9", "title": "Drop the cache", "is_removed": false }]);
            Ok(std::future::ready(Ok(to_host(&found))))
        })
        .async_function("queryMetrics", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("setDaemon", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("undo", |_| Ok(std::future::ready(Ok(HostValue::Null))))
        .async_function("sendAgain", |_| Ok(std::future::ready(Ok(HostValue::Null))));
    super::snap_scroll::with_snap_scroll(module, 0, Rc::default())
}

fn module(mut values: BTreeMap<String, Value>, calls: Rc<RefCell<Calls>>) -> HostModule {
    values.remove("pages");
    values.remove("daemon");
    values.remove("inbox_threads");
    values.remove("archon_activity");
    values.remove("issue_changes");
    values.remove("pull_request_changes");
    let settings_frame = values.contains_key("unavailableLayoutOptions");
    let mut module = HostModule::new("herdr");
    for (name, value) in values {
        module = module.function(name, move |_| Ok(to_host(&value)));
    }
    let shared = calls.clone();
    module = module.function("shared", move |a| {
        Ok(shared.borrow().shared.get(a.string(0)?).map(to_host).unwrap_or(HostValue::Null))
    });
    let shared = calls.clone();
    module = module.function("setShared", move |a| {
        shared.borrow_mut().shared.insert(a.string(0)?.into(), from_host(a.value(1)?));
        Ok(HostValue::Null)
    });
    for name in
        ["run", "playSound", "setAgentOrder", "setWindowTitle", "setBadge", "openOverlay", "closeOverlay", "notify"]
    {
        let calls = calls.clone();
        module = module.function(name, move |a| {
            if name == "run" {
                let command = a.string(0)?;
                let command =
                    crate::commands::find(command).unwrap_or_else(|| panic!("unknown shipped mod command {command}"));
                let args = a.get(1).map(from_host).unwrap_or(Value::Null);
                crate::commands::validate_args(command, &args).unwrap();
            }
            calls.borrow_mut().effects.push((name.into(), (0..2).filter_map(|i| a.get(i).map(from_host)).collect()));
            Ok(if name == "openOverlay" || name == "notify" { "fixture-overlay".into() } else { HostValue::Null })
        });
    }
    module = module.async_function("knownAgents", |_| Ok(async { Ok(HostValue::Array(vec![])) }));
    module = module.async_function("pickFolder", |_| Ok(async { Ok(HostValue::Null) }));
    module = module.async_function("pickFiles", |_| Ok(async { Ok(HostValue::Null) }));
    module = module.async_function("nextCommand", |_| Ok(std::future::pending::<herdr_shell::HostResult>()));
    module = module.cancellable_async_function("watchFolder", HostValue::Array(vec![]), |_| {
        Ok(std::future::pending::<herdr_shell::HostResult>())
    });
    for name in ["exec", "hc", "readTextFile", "writeTextFile"] {
        let calls = calls.clone();
        module = module.async_function(name, move |a| {
            let first = a.get(0).map(from_host).unwrap_or(Value::Null);
            let reply = match name {
                "readTextFile" if first == "/fixture/app/settings.json" || first == "/fixture/.ssh/config" => Some(Value::Null),
                "writeTextFile" if first == "/fixture/app/settings.json" => Some(Value::Null),
                "readTextFile" => first
                    .as_str()
                    .and_then(|p| p.strip_prefix("/fixture/app/layouts/"))
                    .and_then(|p| p.strip_suffix(".json"))
                    .filter(|n| crate::window::shipped_layouts().contains(n))
                    .map(|_| json!("{}")),
                "hc" if first == json!(["machine", "ls", "--json"]) => {
                    Some(json!({"code":0,"stdout":"{\"machines\":[{\"name\":\"remote\",\"state\":\"online\"}]}","stderr":""}))
                }
                "hc" if first == json!(["machine", "add", "host", "--json"]) => {
                    Some(json!({"code":1,"stdout":"{\"error\":{\"kind\":\"host_key\",\"message\":\"unknown host key\"}}","stderr":""}))
                }
                // The Config page lists the models of two harnesses.
                "exec" if first == "agy" || first == "pi" => Some(json!({"code":0,"stdout":"","stderr":""})),
                // The files panel lists a folder with sh: kind and name pairs.
                "exec" if first == "sh" && a.get(1).map(from_host).and_then(|v| v.get(2).cloned()) == Some(json!("files")) => {
                    Some(json!({"code":0,"stdout":"d\u{0}src\u{0}f\u{0}README.md\u{0}","stderr":""}))
                }
                "exec" if first == "wsl.exe" && a.get(1).map(from_host) == Some(json!(["--list", "--quiet"])) => {
                    Some(json!({"code":0,"stdout":"Ubuntu\nDebian\ndocker-desktop\n","stderr":""}))
                }
                "exec"
                    if first == "git"
                        && [
                            json!(["rev-parse", "--show-toplevel"]),
                            json!(["rev-parse", "--path-format=absolute", "--show-toplevel"]),
                            json!(["rev-parse", "--path-format=absolute", "--git-common-dir"]),
                            json!(["status", "--porcelain=v2", "--branch"]),
                            json!(["--no-optional-locks", "-c", "core.fsmonitor=false", "status", "--porcelain=v2", "--branch"]),
                            json!(["--no-optional-locks", "-c", "core.fsmonitor=false", "status", "--porcelain"]),
                            json!(["rev-parse", "--abbrev-ref", "HEAD"]),
                        ]
                        .contains(&a.get(1).map(from_host).unwrap_or(Value::Null)) =>
                {
                    Some(json!({"code":128,"stdout":"","stderr":"fixture: not a git repository"}))
                }
                _ => None,
            };
            let result = if let Some(reply) = reply {
                Ok(to_host(&reply))
            } else {
                let message = format!("unexpected {name}: {first}, {:?}", a.get(1));
                calls.borrow_mut().unexpected.push(message.clone());
                Err(HostError::new(message))
            };
            Ok(std::future::ready(result))
        });
    }
    if settings_frame {
        module.declarations(super::settings_frame_declarations())
    } else {
        module.declarations(DECLARATIONS)
    }
}

#[gpui::test]
fn mod_copies_share_code_without_sharing_props_state_or_lifetime(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let root = staged.0.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("main.js"),
        r#"
import { View, div } from 'gpui-kit';
import { props, mark, next } from 'copy';
const evaluation = mark();
const row = globalThis.__template(value => div().child(value));
export default class Panel extends View {
  init(_, cx) {
    if (props() === 'bad') throw Error('bad props');
    this.count = 0;
    this.count++;
    this.async = 'waiting';
    cx.spawn(async cx => { await next(); this.async = props(); cx.notify(); });
  }
  render() { return row(props() + ':' + this.count + ':' + evaluation + ':' + this.async); }
}
"#,
    )
    .unwrap();
    let marks = Rc::new(Cell::new(0));
    let policy = |name: &'static str| {
        let marks = marks.clone();
        Policy::new()
            .with_host_module(
                HostModule::new("copy")
                    .function("props", move |_| Ok(name.into()))
                    .function("mark", move |_| {
                        marks.set(marks.get() + 1);
                        Ok((marks.get() as f64).into())
                    })
                    .async_function("next", |_| Ok(std::future::ready(Ok(HostValue::Null)))),
            )
            .unwrap()
    };
    let runtime = ShellRuntime::new_isolated().unwrap();
    let window = cx.add_window(|_, _| Empty);
    let (first, mut second) = window
        .update(cx, |_, window, cx| {
            let mut first = DescriptionSession::load(runtime.clone(), &root, policy("A"), window, cx).unwrap();
            let mut second = DescriptionSession::load(runtime.clone(), &root, policy("B"), window, cx).unwrap();
            assert!(first.describe(window, cx).unwrap().contains("A:1:1"));
            assert!(second.describe(window, cx).unwrap().contains("B:1:1"));
            assert!(DescriptionSession::load(runtime.clone(), &root, policy("bad"), window, cx).is_err());
            (first, second)
        })
        .unwrap();
    cx.run_until_parked();
    drop(first);
    cx.run_until_parked();
    window
        .update(cx, |_, window, cx| {
            let tree = second.describe(window, cx).unwrap();
            assert!(tree.contains("B:1:1:B"), "{tree}");
        })
        .unwrap();
    drop(second);
    cx.run_until_parked();
    window
        .update(cx, |_, window, cx| {
            let mut reopened = DescriptionSession::load(runtime.clone(), &root, policy("C"), window, cx).unwrap();
            assert!(reopened.describe(window, cx).unwrap().contains("C:1:1"));
        })
        .unwrap();
    assert_eq!(marks.get(), 1, "reopening and failed init must reuse evaluated code");
    window.update(cx, |_, window, _| window.remove_window()).unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn changes_retries_when_the_files_copy_owning_its_git_scan_closes_or_reloads(cx: &mut TestAppContext) {
    use std::time::Duration;

    cx.update(herdr_shell::init);
    for started in [false, true] {
        for reload in [false, true] {
            let staged = Staged::new();
            let runtime = ShellRuntime::new_isolated().unwrap();
            let files_entry = staged.0.join("mods/files/main.js");
            let files_source = std::fs::read_to_string(&files_entry).unwrap();
            // GPUI advances the timers, so use the same clock for scan timestamps.
            // Files loads first and sets Date.now() for both mods in this VM.
            std::fs::write(
                &files_entry,
                format!("import {{ now }} from 'test-clock'; Date.now = now;\n{files_source}"),
            )
            .unwrap();
            let revision = Rc::new(Cell::new(0));
            let source_revision = revision.clone();
            runtime.set_source_revision_provider(move |_| Some(source_revision.get()));
            let git_calls = Rc::new(Cell::new(0));
            let calls = git_calls.clone();
            let preview_reads = Rc::new(Cell::new(0));
            let reads = preview_reads.clone();
            let mut values = fixture(true, Value::Null, updates());
            values.insert("focused".into(), Value::Null);
            let herdr = module(values, Rc::new(RefCell::new(Calls::default())))
                .async_function("exec", move |a| {
                    let args = strings(a.get(1));
                    let (output, blocked) = if a.string(0)? == "sh" {
                        ("f\0recovered.txt\0", false)
                    } else if args.iter().any(|arg| arg == "--show-toplevel") {
                        ("/fixture/project\n", false)
                    } else {
                        assert!(args.iter().any(|arg| arg == "status"), "{args:?}");
                        calls.set(calls.get() + 1);
                        ("?? recovered.txt\0", started && calls.get() == 1)
                    };
                    Ok(async move {
                        if blocked {
                            std::future::pending().await
                        } else {
                            Ok(to_host(&json!({"code":0,"stdout":output,"stderr":""})))
                        }
                    })
                })
                .async_function("readTextFile", move |a| {
                    assert_eq!(a.string(0)?, "/fixture/project/recovered.txt");
                    reads.set(reads.get() + 1);
                    Ok(std::future::ready(Ok("recovered diff".into())))
                });
            let executor = cx.executor();
            let epoch = executor.now();
            let clock = HostModule::new("test-clock")
                .function("now", move |_| Ok((executor.now().duration_since(epoch).as_millis() as f64).into()));
            let policy = Policy::new().with_host_module(herdr).unwrap().with_host_module(clock).unwrap();
            herdr_shell::policy::set_default(policy);

            let window = cx.add_window(|_, _| Empty);
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            let files = visual.update(|window, cx| runtime.try_load(staged.0.join("mods/files"), window, cx).unwrap());
            visual.run_until_parked();
            let changes = visual.update(|window, cx| {
                let root = runtime.try_load(staged.0.join("mods/changes"), window, cx).unwrap();
                let view: gpui::Entity<herdr_shell::ScriptView> = root.read(cx).content().clone().downcast().unwrap();
                window.replace_root(cx, |_, _| RootedView(root));
                view
            });
            visual.run_until_parked();
            if started {
                visual.executor().advance_clock(Duration::from_millis(25));
                visual.run_until_parked();
            }
            assert_eq!(git_calls.get(), usize::from(started));

            visual.update(|window, cx| {
                if reload {
                    std::fs::write(
                        &files_entry,
                        r#"
                        import { View, div } from "gpui-kit";
                        export default class extends View { render() { return div(); } }
                    "#,
                    )
                    .unwrap();
                    revision.set(1);
                    runtime.reload_now(&files, window, cx).unwrap();
                } else {
                    runtime.close_now(&files, Instant::now() + Duration::from_millis(250), window, cx);
                }
            });
            drop(files);
            visual.run_until_parked();
            for _ in 0..4 {
                visual.executor().advance_clock(Duration::from_millis(50));
                visual.run_until_parked();
            }
            assert_eq!(git_calls.get(), 1 + usize::from(started), "started={started}, reload={reload}");
            let tree = visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                changes.read(cx).snapshot().unwrap().debug_tree()
            });
            assert!(tree.contains("recovered.txt"), "{tree}");
            assert_eq!(preview_reads.get(), 1, "started={started}, reload={reload}");
            visual.update(|window, _| window.remove_window());
        }
    }
}

#[gpui::test]
fn mod_code_revisions_share_successes_and_failures_without_poisoning_old_copies(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let root = staged.0.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("main.js"),
        r#"
import { View, div } from 'gpui-kit';
import { version } from './part.js';
export default class Panel extends View { render() { return div().child('version:' + version); } }
"#,
    )
    .unwrap();
    std::fs::write(root.join("part.js"), "import { mark } from 'copy'; mark(); export const version = 1;").unwrap();
    let marks = Rc::new(Cell::new(0));
    let policy = || {
        let marks = marks.clone();
        Policy::new()
            .with_host_module(HostModule::new("copy").function("mark", move |_| {
                marks.set(marks.get() + 1);
                Ok(HostValue::Null)
            }))
            .unwrap()
    };
    let runtime = ShellRuntime::new_isolated().unwrap();
    let window = cx.add_window(|_, _| Empty);
    window
        .update(cx, |_, window, cx| {
            let mut old = DescriptionSession::load(runtime.clone(), &root, policy(), window, cx).unwrap();
            for version in [2, 3] {
                std::fs::write(
                    root.join("part.js"),
                    format!(
                        "import {{ mark }} from 'copy'; mark(); export const version = {version};{}",
                        " ".repeat(version)
                    ),
                )
                .unwrap();
                for _ in 0..20 {
                    let mut new = DescriptionSession::load(runtime.clone(), &root, policy(), window, cx).unwrap();
                    assert!(new.describe(window, cx).unwrap().contains(&format!("version:{version}")));
                }
            }
            assert_eq!(marks.get(), 3);
            std::fs::write(
                root.join("part.js"),
                "import { mark } from 'copy'; mark(); throw Error('broken save'); export const version = 4;",
            )
            .unwrap();
            for _ in 0..20 {
                assert!(DescriptionSession::load(runtime.clone(), &root, policy(), window, cx).is_err());
            }
            assert_eq!(marks.get(), 4, "a failed revision evaluates once, not on every open");
            assert!(old.describe(window, cx).unwrap().contains("version:1"));
            std::fs::write(root.join("part.js"), "import { mark } from 'copy'; mark(); export const version = 5;")
                .unwrap();
            let mut fixed = DescriptionSession::load(runtime.clone(), &root, policy(), window, cx).unwrap();
            assert!(fixed.describe(window, cx).unwrap().contains("version:5"));
            assert_eq!(marks.get(), 5);
            assert!(
                DescriptionSession::load(runtime.clone(), &root, Policy::new(), window, cx).is_err(),
                "an ungranted host module must not reuse another policy's linked class"
            );
        })
        .unwrap();
    window.update(cx, |_, window, _| window.remove_window()).unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn mod_host_imports_keep_sync_async_and_missing_export_surfaces_distinct(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let root = staged.0.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("main.js"),
        r#"
import { View, div } from 'gpui-kit';
import { value } from 'copy';
export default class Panel extends View {
  init() { this.kind = typeof value(); }
  render() { return div().child('kind:' + this.kind); }
}
"#,
    )
    .unwrap();
    let runtime = ShellRuntime::new_isolated().unwrap();
    let window = cx.add_window(|_, _| Empty);
    window
        .update(cx, |_, window, cx| {
            let sync = HostModule::new("copy").function("value", |_| Ok(HostValue::Number(1.0)));
            let mut a = DescriptionSession::load(
                runtime.clone(),
                &root,
                Policy::new().with_host_module(sync).unwrap(),
                window,
                cx,
            )
            .unwrap();
            assert!(a.describe(window, cx).unwrap().contains("kind:number"));
            let asynchronous =
                HostModule::new("copy").async_function("value", |_| Ok(std::future::ready(Ok(HostValue::Null))));
            let mut b = DescriptionSession::load(
                runtime.clone(),
                &root,
                Policy::new().with_host_module(asynchronous).unwrap(),
                window,
                cx,
            )
            .unwrap();
            assert!(b.describe(window, cx).unwrap().contains("kind:object"));
            let missing = HostModule::new("copy").function("other", |_| Ok(HostValue::Null));
            assert!(
                DescriptionSession::load(
                    runtime.clone(),
                    &root,
                    Policy::new().with_host_module(missing).unwrap(),
                    window,
                    cx
                )
                .is_err()
            );
            assert!(a.describe(window, cx).unwrap().contains("kind:number"));
        })
        .unwrap();
    window.update(cx, |_, window, _| window.remove_window()).unwrap();
    cx.run_until_parked();
}

struct Empty;
impl gpui::Render for Empty {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        gpui::div()
    }
}

fn describe(
    cx: &mut TestAppContext,
    staged: &Staged,
    entry: &str,
    populated: bool,
    props: Value,
    update: Value,
    setup: Option<&str>,
) -> anyhow::Result<String> {
    describe_with_values(cx, staged, entry, fixture(populated, props, update), setup)
}

fn describe_with_values(
    cx: &mut TestAppContext,
    staged: &Staged,
    entry: &str,
    mut values: BTreeMap<String, Value>,
    setup: Option<&str>,
) -> anyhow::Result<String> {
    if entry == "frame/settings" {
        values.insert("unavailableLayoutOptions".into(), json!({}));
    }
    let calls = Rc::new(RefCell::new(Calls::default()));
    static NEXT_STORE: AtomicU64 = AtomicU64::new(0);
    let policy = Policy::new()
        .with_storage_path(staged.0.join(format!("store-{}.json", NEXT_STORE.fetch_add(1, Ordering::Relaxed))))
        .with_capabilities(Capabilities::new().storage(true).read_roots([staged.0.clone()]))
        .with_host_module(egregore_module(&values))?
        .with_host_module(module(values, calls.clone()))?;
    let runtime = ShellRuntime::new_isolated_with_components(crate::config_keys::components())?;
    let root = setup.map(|s| staged.wrapper(entry, s)).unwrap_or_else(|| staged.0.join(entry));
    let window = cx.add_window(|_, _| Empty);
    let result = window.update(cx, |_, window, cx| {
        let mut session = DescriptionSession::load(runtime, root, policy, window, cx)?;
        let first = session.describe(window, cx)?;
        let second = session.describe(window, cx)?;
        assert!(!first.is_empty() && !second.is_empty(), "empty description: {entry}");
        Ok(second)
    })?;
    window.update(cx, |_, window, _| window.remove_window())?;
    // localStorage writes land on the executor: let them finish while the
    // staged folder is still there, or they recreate it after its drop.
    cx.run_until_parked();
    assert!(calls.borrow().unexpected.is_empty(), "{entry}: {:?}", calls.borrow().unexpected);
    result
}

fn props() -> Value {
    json!({"overlay":"o1","pane":"p1","terminal":"t1","space":"s1","tab":"pane","target":{"pane":"p1","terminal":"t1","id":"s1","space":"s1"},"title":"Fixture","value":"Name","message":"A prefilled message","command":{"name":"space.rename","args":{"id":"s1"}},"notification":{"title":"Finished","body":"Build done","action":{"name":"app.help"}},"action":"new"})
}

#[gpui::test]
fn shipped_initial_descriptions(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let start = Instant::now();
    let staged = Staged::new();
    let entries = staged.entries();
    let mut count = 0;
    for entry in &entries {
        for populated in [false, true] {
            let mut values = fixture(populated, props(), updates());
            if matches!(entry.as_str(), "mods/sheet-side" | "mods/sheet-tabs") {
                values.insert("checking".into(), json!(true));
            }
            describe_with_values(cx, &staged, entry, values, None)
                .unwrap_or_else(|e| panic!("{entry}/{}: {e:#}", if populated { "populated" } else { "empty" }));
            count += 1;
        }
    }
    eprintln!("{count} initial-description cases ({} entries, each twice): {:?}", entries.len(), start.elapsed());
}

#[gpui::test]
fn herdr_sidebar_renders_its_lists_and_menus(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for (props, expected) in [
        (json!({"part":"spaces"}), "Spaces"),
        (json!({"part":"agents"}), "Agents"),
        (json!({"part":"top"}), "Search"),
        (json!({"part":"foot"}), "This computer"),
        (json!({"menu":"machines"}), "Manage machines"),
        (json!({"menu":"space","space":"s1"}), "Color"),
        (json!({"menu":"usage","harness":"claude"}), "Tokens written"),
        (json!({"part":"lists","look":"pages"}), "Usage"),
    ] {
        let mut values = fixture(true, props, updates());
        values.insert("checking".into(), json!(true));
        let tree = describe_with_values(cx, &staged, "mods/sheet-side", values, None).unwrap();
        assert!(tree.contains(expected), "{tree}");
    }
}

#[gpui::test]
fn sidebar_with_pages_names_each_page_and_folded_draws_only_the_counts(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for (width, names_shown) in [(252, true), (54, false)] {
        // Setup
        let mut values = fixture(true, json!({"part":"lists","look":"pages"}), updates());
        values.insert("checking".into(), json!(true));
        values.insert(
            "pages".into(),
            json!([
                {"mod":"inbox","name":"Inbox","icon":"mods/inbox/inbox.svg","count":11,"listed":true},
                {"mod":"metrics","name":"Metrics","icon":"mods/metrics/metrics.svg","count":null,"listed":true},
            ]),
        );
        values.get_mut("layout").unwrap()["children"][0]["size"] = json!({ "px": width });

        // Execute
        let tree = describe_with_values(cx, &staged, "mods/sheet-side", values, None).unwrap();

        // Assert
        for name in ["Inbox", "Metrics", "Spaces", "Local"] {
            assert_eq!(tree.contains(&format!("text \"{name}\"")), names_shown, "{name} at {width}px: {tree}");
        }
        assert!(tree.contains("text \"11\""), "the count shows at {width}px: {tree}");
    }
}

/// A mod's localStorage write lands on the executor; one that lands after the
/// staged folder's drop recreates it, and the folder outlives the test.
#[gpui::test]
fn a_described_mod_leaves_no_folder_behind(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let path = staged.0.clone();
    describe(cx, &staged, "mods/agents", true, props(), updates(), None).unwrap();
    drop(staged);
    cx.run_until_parked();
    assert!(
        !path.exists(),
        "left behind: {:?}",
        std::fs::read_dir(&path).map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>())
    );
}

#[gpui::test]
fn brand_leaves_room_for_macos_traffic_lights_only_outside_full_screen(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for (fullscreen, inset) in [(false, true), (true, false)] {
        let mut values = fixture(true, props(), updates());
        values.insert(
            "window".into(),
            json!({"platform":"macos","titlebar":"none","fullscreen":fullscreen,"buttons":false}),
        );
        let tree = describe_with_values(cx, &staged, "mods/workspace-chrome", values, None).unwrap();
        let root = tree.lines().next().unwrap();
        assert_eq!(root.contains(".pl[Number(76.0)]"), inset, "fullscreen={fullscreen}: {tree}");
    }
}

#[gpui::test]
fn tabs_leave_room_for_macos_traffic_lights(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for (platform, titlebar, fullscreen, width, lights, zoom, expected) in [
        ("macos", "none", false, 44, true, 1.0, 32),
        ("macos", "none", false, 44, true, 0.5, 108),
        ("macos", "none", false, 44, true, 2.0, 10),
        ("macos", "none", false, 60, true, 1.0, 16),
        ("macos", "none", false, 76, true, 1.0, 10),
        ("macos", "none", false, 268, true, 1.0, 10),
        ("macos", "none", true, 44, true, 1.0, 10),
        ("macos", "system", false, 44, true, 1.0, 10),
        ("macos", "none", false, 44, false, 1.0, 10),
        ("linux", "none", false, 44, true, 1.0, 10),
        ("windows", "none", false, 44, true, 1.0, 10),
    ] {
        let mut values = fixture(true, props(), updates());
        values.insert(
            "window".into(),
            json!({"platform":platform,"titlebar":titlebar,"fullscreen":fullscreen,"buttons":false}),
        );
        values.get_mut("settings").unwrap()["zoom"] = json!(zoom);
        let layout = values.get_mut("layout").unwrap();
        layout["children"][0]["size"]["px"] = json!(width);
        if !lights {
            layout.as_object_mut().unwrap().remove("traffic_lights");
        }
        let tree = describe_with_values(cx, &staged, "mods/tabs", values, None).unwrap();
        let root = tree.lines().next().unwrap();
        assert!(
            root.contains(&format!(".pl[Number({expected}.0)]")),
            "{platform}/{titlebar}/{fullscreen}/{width}/{lights}: {tree}"
        );
        assert!(tree.contains("tab-tab1"), "first tab must remain visible: {tree}");
    }
}

#[gpui::test]
fn herdr_tabs_keep_window_controls_and_the_active_tab_in_narrow_windows(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for platform in ["linux", "windows"] {
        for (width, sidebar, panels) in [(640, 268, true), (530, 268, false), (420, 268, false), (420, 44, true)] {
            let mut values = fixture(true, props(), updates());
            values.insert("checking".into(), json!(true));
            values.insert("window".into(), json!({"platform":platform,"buttons":true,"maximized":true}));
            values.get_mut("settings").unwrap()["zoom"] = json!(1.6);
            values.get_mut("layout").unwrap()["children"][0]["size"]["px"] = json!(sidebar);
            // A layout whose tab row has no block for the window's buttons, such as a copy from before there was one.
            values.get_mut("layout").unwrap()["children"][1]["children"].as_array_mut().unwrap().remove(0);
            let setup = format!("this.rowWidth = {} * 1.6;", width - sidebar);
            let tree = describe_with_values(cx, &staged, "mods/sheet-tabs", values, Some(&setup)).unwrap();
            for visible in ["tab-tab1", "tab-new", "win-min.svg", "win-restore.svg", "win-close.svg"] {
                assert!(tree.contains(visible), "{platform}, {width}, {sidebar}: {tree}");
            }
            assert_eq!(tree.contains("mods/files/file.svg"), panels, "{tree}");
            assert_eq!(tree.contains("mods/changes/changes.svg"), panels, "{tree}");
        }
    }
}

#[gpui::test]
fn herdr_tabs_clear_the_native_traffic_lights_on_a_rail(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for (fullscreen, sidebar, inset) in [(false, 44, 32), (false, 268, 11), (true, 44, 11)] {
        let mut values = fixture(true, props(), updates());
        values.insert("checking".into(), json!(true));
        values.insert(
            "window".into(),
            json!({"platform":"macos","titlebar":"none","fullscreen":fullscreen,"buttons":false}),
        );
        values.get_mut("layout").unwrap()["children"][0]["size"]["px"] = json!(sidebar);
        let tree = describe_with_values(cx, &staged, "mods/sheet-tabs", values, None).unwrap();
        assert!(tree.lines().next().unwrap().contains(&format!(".pl[Number({inset}.0)]")), "{tree}");
        assert!(!tree.contains("mods/tabs/win-"), "{tree}");
    }
}

#[gpui::test]
fn windows_tab_buttons_use_matching_vector_icons(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for platform in ["windows", "linux"] {
        for maximized in [false, true] {
            let mut values = fixture(true, props(), updates());
            values.insert("window".into(), json!({"platform":platform,"buttons":true,"maximized":maximized}));
            let tree = describe_with_values(cx, &staged, "mods/tabs", values, None).unwrap();
            if platform == "windows" {
                for icon in ["win-min.svg", if maximized { "win-restore.svg" } else { "win-max.svg" }, "win-close.svg"]
                {
                    assert!(tree.contains(icon), "missing {icon}: {tree}");
                }
            } else {
                assert!(!tree.contains("mods/tabs/win-"), "{tree}");
                assert!(tree.contains("mods/pane/close.svg"), "{tree}");
            }
        }
    }
}

#[gpui::test]
fn font_pickers_contain_scroll_on_the_wrapper(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for which in ["font", "ui_font"] {
        let mut p = props();
        p["section"] = json!("look");
        let tree =
            describe(cx, &staged, "frame/settings", true, p, updates(), Some(&format!("this.picking = '{which}';")))
                .unwrap();
        let scroll = tree.lines().find(|line| line.contains(&format!("st-fl-{which}"))).unwrap();
        assert!(scroll.contains("overflow_y_scrollbar"), "{tree}");
        assert!(!scroll.contains("on_scroll_wheel"), "the native scroller must receive the event: {tree}");
        assert_eq!(tree.matches("on_scroll_wheel").count(), 1, "the wrapper must stop scroll chaining: {tree}");
    }
}

struct RootedView(gpui::Entity<herdr_shell::ShellRoot>);
impl gpui::Render for RootedView {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        self.0.clone()
    }
}

#[gpui::test]
fn a_mod_hears_a_pinch_only_over_its_element(cx: &mut TestAppContext) {
    use gpui::{Modifiers, PinchEvent, TouchPhase, VisualTestContext, point, px};

    cx.update(herdr_shell::init);
    let staged = Staged::new();
    std::fs::write(
        staged.0.join("main.js"),
        r#"
import { View, div } from "gpui-kit";
import { v_flex } from "gpui-base";
export default class Demo extends View {
  init() { this.log = []; }
  render() {
    return v_flex().w(300).h(200)
      .child(div().w(100).h(50).on_pinch((event, cx) => {
        this.log.push(`${event.delta}:${event.touch_phase}:${event.local_position.x}:${event.modifiers.platform}`);
        cx.notify();
      }))
      .child(div().child(`log=${this.log.join(" ")}`));
  }
}
"#,
    )
    .unwrap();
    let runtime = ShellRuntime::new_isolated().unwrap();
    let window = cx.add_window(|window, cx| RootedView(runtime.try_load(&staged.0, window, cx).unwrap()));
    let mut context = VisualTestContext::from_window(window.into(), cx);
    context.update(|window, cx| window.draw(cx).clear(cx));
    let view: gpui::Entity<herdr_shell::ScriptView> = window
        .root(&mut context)
        .unwrap()
        .read_with(&context, |root, cx| root.0.read(cx).content().clone().downcast().unwrap());

    let pinch = |x: f32, delta: f32, phase: TouchPhase, platform: bool| PinchEvent {
        position: point(px(x), px(20.)),
        delta,
        modifiers: Modifiers { platform, ..Modifiers::default() },
        phase,
    };
    // A hitbox counts as hovered only once the last input is the pointer.
    context.simulate_mouse_move(point(px(20.), px(20.)), None, Modifiers::default());
    context.simulate_event(pinch(20., 0.5, TouchPhase::Moved, true));
    // Outside the element: GPUI only calls the listener on its hitbox.
    context.simulate_event(pinch(250., 0.25, TouchPhase::Moved, false));
    context.simulate_event(pinch(30., -0.25, TouchPhase::Ended, false));
    context.run_until_parked();
    context.update(|window, cx| window.draw(cx).clear(cx));

    let tree = context
        .update(|_, cx| view.read(cx).snapshot().map(herdr_shell::RenderSnapshot::debug_tree).unwrap_or_default());
    assert!(tree.contains("log=0.5:moved:20:true -0.25:ended:30:false"), "{tree}");
}

#[gpui::test]
fn a_mod_hears_mouse_back_and_forward_buttons(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, NavigationDirection, VisualTestContext, point, px};

    cx.update(herdr_shell::init);
    let staged = Staged::new();
    std::fs::write(
        staged.0.join("main.js"),
        r#"
import { View, div } from "gpui-kit";
import { v_flex, h_flex, Popover } from "gpui-base";
export default class Demo extends View {
  init() { this.log = []; }
  render() {
    return v_flex().w(300).h(200)
      .child(
        h_flex()
          .child(
            div().id("target").w(100).h(50)
              .on_mouse_down("back", (event, cx) => {
                this.log.push(`down:${event.button}`);
                cx.notify();
              })
              .on_mouse_up("back", (event, cx) => {
                this.log.push(`up:${event.button}`);
                cx.notify();
              })
              .on_mouse_down("forward", (event, cx) => {
                this.log.push(`down:${event.button}`);
                cx.notify();
              })
              .on_mouse_up("forward", (event, cx) => {
                this.log.push(`up:${event.button}`);
                cx.notify();
              })
              .on_mouse_down_out((event, cx) => {
                this.log.push(`out:${event.button}`);
                cx.notify();
              }),
          )
          .child(
            Popover.new("nav-pop")
              .mouse_button("back")
              .on_open_change((open, cx) => {
                this.log.push(`pop:${open}`);
                cx.notify();
              })
              .trigger(div().id("pop-trigger").w(100).h(50).child("trigger"))
              .content(div().child("pop-opened")),
          ),
      )
      .child(div().child(`log=${this.log.join(" ")}`));
  }
}
"#,
    )
    .unwrap();
    let runtime = ShellRuntime::new_isolated().unwrap();
    let window = cx.add_window(|window, cx| RootedView(runtime.try_load(&staged.0, window, cx).unwrap()));
    let mut context = VisualTestContext::from_window(window.into(), cx);
    context.update(|window, cx| window.draw(cx).clear(cx));
    let view: gpui::Entity<herdr_shell::ScriptView> = window
        .root(&mut context)
        .unwrap()
        .read_with(&context, |root, cx| root.0.read(cx).content().clone().downcast().unwrap());

    let inside = point(px(20.), px(20.));
    let pop_trigger = point(px(140.), px(20.));
    let outside = point(px(260.), px(20.));
    let back = MouseButton::Navigate(NavigationDirection::Back);
    let forward = MouseButton::Navigate(NavigationDirection::Forward);

    context.simulate_mouse_move(inside, None, Modifiers::default());
    context.simulate_mouse_down(inside, MouseButton::Left, Modifiers::default());
    context.simulate_mouse_up(inside, MouseButton::Left, Modifiers::default());
    context.simulate_mouse_down(inside, back, Modifiers::default());
    context.simulate_mouse_up(inside, back, Modifiers::default());
    context.simulate_mouse_down(inside, forward, Modifiers::default());
    context.simulate_mouse_up(inside, forward, Modifiers::default());
    context.simulate_mouse_down(outside, back, Modifiers::default());
    context.simulate_mouse_up(outside, back, Modifiers::default());
    context.simulate_mouse_down(outside, forward, Modifiers::default());
    context.simulate_mouse_up(outside, forward, Modifiers::default());
    // Left press on a back-button popover trigger must not open it; back press opens it.
    context.simulate_mouse_down(pop_trigger, MouseButton::Left, Modifiers::default());
    context.simulate_mouse_up(pop_trigger, MouseButton::Left, Modifiers::default());
    context.simulate_mouse_down(pop_trigger, back, Modifiers::default());
    context.simulate_mouse_up(pop_trigger, back, Modifiers::default());
    context.run_until_parked();
    context.update(|window, cx| window.draw(cx).clear(cx));

    let tree = context
        .update(|_, cx| view.read(cx).snapshot().map(herdr_shell::RenderSnapshot::debug_tree).unwrap_or_default());
    assert!(
        tree.contains("log=down:back up:back down:forward up:forward out:back out:forward out:left out:back pop:true"),
        "expected back/forward handlers, on_mouse_down_out buttons, and back-button popover: {tree}"
    );
}

#[gpui::test]
fn a_mod_reads_a_text_view_selection_once_it_settles(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, VisualTestContext, point, px};

    cx.update(herdr_shell::init);
    let staged = Staged::new();
    std::fs::write(
        staged.0.join("main.js"),
        r#"
import { View, div } from "gpui-kit";
import { TextView, v_flex } from "gpui-base";
export default class Demo extends View {
  init() { this.log = []; this.word = "**wörld**"; }
  render() {
    const view = (id, text) => div().h(40).child(TextView.markdown(id, text).selectable(true)
      .on_selection_change((s, cx) => {
        this.log.push(s ? `${s.text}:${text.slice(s.range.start, s.range.end)}:${s.position ? "at" : "-"}` : "null");
        if (s && id === "word") this.word = "replacement";
        cx.notify();
      }));
    return v_flex().w(300).h(200)
      .child(view("drag", "😀 héllo **wörld**"))
      .child(view("word", this.word))
      .child(div().child(`log=${this.log.join(" ")}`));
  }
}
"#,
    )
    .unwrap();
    let runtime = ShellRuntime::new_isolated().unwrap();
    let window = cx.add_window(|window, cx| RootedView(runtime.try_load(&staged.0, window, cx).unwrap()));
    let mut context = VisualTestContext::from_window(window.into(), cx);
    context.update(|window, cx| window.draw(cx).clear(cx));
    let view: gpui::Entity<herdr_shell::ScriptView> = window
        .root(&mut context)
        .unwrap()
        .read_with(&context, |root, cx| root.0.read(cx).content().clone().downcast().unwrap());
    let settle = |context: &mut VisualTestContext| {
        context.run_until_parked();
        context.update(|window, cx| window.draw(cx).clear(cx));
        context.run_until_parked();
    };
    let press = |context: &mut VisualTestContext, x: f32, y: f32, click_count: usize| {
        let position = point(px(x), px(y));
        let modifiers = Modifiers::default();
        context.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers,
            click_count,
            first_mouse: false,
        });
        context.simulate_event(MouseUpEvent { button: MouseButton::Left, position, modifiers, click_count });
        settle(context);
    };

    let snapshot = |context: &VisualTestContext| {
        view.read_with(context, |view, _| {
            view.snapshot().map(herdr_shell::RenderSnapshot::debug_tree).unwrap_or_default()
        })
    };

    // A drag reports on release, with offsets into the Markdown it came from.
    context.simulate_mouse_down(point(px(1.), px(8.)), MouseButton::Left, Modifiers::default());
    context.simulate_mouse_move(point(px(290.), px(8.)), MouseButton::Left, Modifiers::default());
    settle(&mut context);
    let tree = snapshot(&context);
    assert!(tree.contains("log=\""), "{tree}");
    context.simulate_mouse_up(point(px(290.), px(8.)), MouseButton::Left, Modifiers::default());
    settle(&mut context);
    let (copy, select_all) = if cfg!(target_os = "macos") { ("cmd-c", "cmd-a") } else { ("ctrl-c", "ctrl-a") };
    let copied_text = |context: &mut VisualTestContext| {
        context.simulate_keystrokes(copy);
        context.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
    };
    assert_eq!(copied_text(&mut context), "😀 héllo wörld");
    context.simulate_keystrokes(select_all);
    settle(&mut context);
    assert_eq!(copied_text(&mut context), "😀 héllo wörld");
    // Clicking away clears the selection once.
    press(&mut context, 250., 150., 1);
    press(&mut context, 250., 150., 1);
    // The double-click reports a word. The handler replaces that TextView's
    // source, which also clears its selection without a pointer event.
    press(&mut context, 5., 48., 2);
    settle(&mut context);
    let tree = snapshot(&context);
    // The source range ends at the last selected character, before the `**`.
    assert!(
        tree.contains(
            "log=😀 héllo wörld:😀 héllo **wörld:at 😀 héllo wörld:😀 héllo **wörld**:- null wörld:wörld:at null\""
        ),
        "{tree}"
    );
}

#[gpui::test]
fn a_mod_can_show_literal_html_in_a_markdown_text_view(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, VisualTestContext, point, px};
    use gpui_base::TextSelection;

    cx.update(herdr_shell::init);
    let staged = Staged::new();
    std::fs::write(
        staged.0.join("main.js"),
        r#"
import { View, div } from "gpui-kit";
import { TextView, v_flex } from "gpui-base";
export default class Demo extends View {
  init() { this.mode = 0; }
  render() {
    const source = 'hello <b>bold</b> <span title="*a* &amp;">text</span>\n\n<div>\n*b* &amp;\n</div>';
    const text = TextView.markdown("text", source).selectable(true);
    if (this.mode !== 2) text.raw_html(this.mode === 1);
    return v_flex().w(600)
      .child(div().h(40).child("Next").on_click((_, cx) => {
        this.mode = (this.mode + 1) % 3;
        cx.notify();
      }))
      .child(text);
  }
}
"#,
    )
    .unwrap();
    let runtime = ShellRuntime::new_isolated().unwrap();
    let window = cx.add_window(|window, cx| RootedView(runtime.try_load(&staged.0, window, cx).unwrap()));
    let mut context = VisualTestContext::from_window(window.into(), cx);
    let click = |context: &mut VisualTestContext, y| {
        let position = point(px(8.), px(y));
        context.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
        context.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    };
    let select_all = if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" };

    for literal in [true, false, false, true] {
        context.run_until_parked();
        context.update(|window, cx| window.draw(cx).clear(cx));
        click(&mut context, 48.);
        context.simulate_keystrokes(select_all);
        let text = context.update(|window, cx| TextSelection::selected_text(window, cx));
        if literal {
            assert!(text.contains(r#"hello <b>bold</b> <span title="*a* &amp;">text</span>"#), "{text:?}");
            assert!(text.contains("<div>\n*b* &amp;\n</div>"), "{text:?}");
        } else {
            assert!(text.contains("hello bold text"), "{text:?}");
            assert!(!text.contains("<div>"), "{text:?}");
        }
        click(&mut context, 20.);
    }
}

#[gpui::test]
fn a_mod_highlights_a_markdown_source_range(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, VisualTestContext, point, px};

    cx.update(herdr_shell::init);
    let staged = Staged::new();
    std::fs::write(
        staged.0.join("main.js"),
        r##"
import { View, div } from "gpui-kit";
import { TextView, v_flex } from "gpui-base";
export default class Demo extends View {
  init() { this.step = 0; }
  render() {
    const match = "**café**";
    const source = `${this.step ? "😀 prefix" : "😀"} ${match} tail`;
    const start = source.indexOf(match);
    const text = TextView.markdown("text", source);
    if (this.step < 2) text.highlight_range(start, start + match.length, "#be3784");
    return v_flex().w(400)
      .child(div().h(40).child(text))
      .child(div().h(40).child("Next").on_click((_, cx) => {
        this.step++;
        cx.notify();
      }));
  }
}
"##,
    )
    .unwrap();
    let runtime = ShellRuntime::new_isolated().unwrap();
    let window = cx.add_window(|window, cx| RootedView(runtime.try_load(&staged.0, window, cx).unwrap()));
    let mut context = VisualTestContext::from_window(window.into(), cx);
    let painted = |context: &mut VisualTestContext| {
        context.run_until_parked();
        context.update(|window, cx| {
            window.draw(cx).clear(cx);
            let color: gpui::Background = gpui::rgb(0xbe3784).into();
            window
                .painted_quads()
                .into_iter()
                .filter_map(|quad| (quad.background == color).then_some(quad.bounds))
                .collect::<Vec<_>>()
        })
    };
    let next = |context: &mut VisualTestContext| {
        let pos = point(px(8.), px(55.));
        context.simulate_mouse_down(pos, MouseButton::Left, Modifiers::default());
        context.simulate_mouse_up(pos, MouseButton::Left, Modifiers::default());
    };

    let initial = painted(&mut context);
    let [initial] = initial.as_slice() else {
        panic!("expected a highlight for café: {initial:?}");
    };
    next(&mut context);
    let moved = painted(&mut context);
    let [moved] = moved.as_slice() else {
        panic!("expected the highlight to move with café: {moved:?}");
    };
    assert!(moved.left() > initial.left());
    let width_delta = (moved.size.width - initial.size.width).as_f32().abs();
    assert!(width_delta <= 1.0, "highlight width changed: {initial:?} → {moved:?}");
    next(&mut context);
    assert!(painted(&mut context).is_empty());
}

#[gpui::test]
fn theme_tiles_show_the_full_name_on_hover(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let long = "catppuccin-macchiato";
    let mut p = props();
    p["section"] = json!("look");
    let mut values = fixture(true, p, updates());
    let theme = values["theme"].clone();
    values.insert("themes".into(), json!([{ "name": long, "light": false, "colors": theme }]));
    let mut settings = values["settings"].clone();
    settings["theme_dark"] = json!(long);
    values.insert("settings".into(), settings);
    let tree = describe_with_values(cx, &staged, "frame/settings", values, None).unwrap();
    let tile = tree.lines().find(|l| l.contains(&format!("st-t-{long}"))).unwrap();
    assert!(
        tile.contains(":tooltip[Str(\"Catppuccin Macchiato\")]"),
        "the tooltip should show the full title-cased theme name: {tile}"
    );
}

#[gpui::test]
fn confirm_dialog_background_is_square_like_its_frame(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let mut p = props();
    p["title"] = json!("Close space?");
    p["command"] = json!({"name": "space.close", "args": {"id": "s1"}});
    let tree = describe(cx, &staged, "mods/confirm", true, p, updates(), None).unwrap();
    let root = tree.lines().find(|l| l.contains(":id[Str(\"confirm\")]")).unwrap();
    assert!(!root.contains(".rounded"), "the dialog background must be square like its frame: {root}");
}

#[gpui::test]
fn the_kits_own_widgets_have_square_corners(cx: &mut TestAppContext) {
    // Setup / Execute
    cx.update(crate::mods::init);

    // Assert
    let radius = cx.update(|cx| gpui_base::Theme::global(cx).tokens.radius.clone());
    assert_eq!([radius.sm, radius.md, radius.lg, radius.xl], [gpui::px(0.0); 4]);
}

/// Whether a described element has a corner other than `rounded_full`, which status dots keep, or a shadow.
fn is_rounded_or_shadowed(line: &str) -> bool {
    line.replace(".rounded_full", "").contains(".rounded") || line.contains(".shadow")
}

#[gpui::test]
fn the_undo_bar_names_each_change_of_an_archon_by_its_short_name(cx: &mut TestAppContext) {
    // Setup
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let mut values = fixture(false, props(), updates());
    let change = |id: &str, kind: &str, archon: &str| json!({ "id": id, "kind": kind, "archon": archon, "undo_until": 0, "undo_ms": 5000 });
    let changes = [
        change("archon-1", "wake", "triage"),
        change("archon-2", "message", "acme__app___2e-js__docs"),
        change("archon-3", "dismiss", "triage"),
    ];
    values
        .insert("archon_activity".into(), json!({ "running": true, "error": null, "archons": [], "changes": changes }));

    // Execute
    let tree = describe_with_values(cx, &staged, "mods/undo", values, None).unwrap();

    // Assert
    for label in ["Waking triage", "Sending to docs", "Dismissed a message"] {
        assert!(tree.contains(&format!("text {label:?}")), "{label}: {tree}");
    }
}

#[gpui::test]
fn the_undo_bar_names_each_change_of_an_issue(cx: &mut TestAppContext) {
    // Setup
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let actions = ["start", "pause", "resume", "hold", "release", "addToQueue", "removeFromQueue", "bringBackRemoved"];
    let change = |(id, action): (usize, &str), state: &str| {
        json!({ "id": format!("issue-{id}"), "work": "acme/app#7", "project": "acme/app", "issue": "#7", "action": action,
            "state": state, "undo_until": 0, "undo_ms": 8000 })
    };
    let mut changes: Vec<_> = actions.into_iter().enumerate().map(|named| change(named, "applied")).collect();
    changes.push(change((8, "start"), "not_applied"));
    let mut values = fixture(false, props(), updates());
    values.insert("issue_changes".into(), json!(changes));

    // Execute
    let tree = describe_with_values(cx, &staged, "mods/undo", values, None).unwrap();

    // Assert
    for label in [
        "Starting #7",
        "Paused #7",
        "Resuming #7",
        "Holding #7 for review",
        "Hold removed from #7",
        "Added #7",
        "Removed #7",
        "Brought back #7",
        "Not applied. Starting #7",
    ] {
        assert!(tree.contains(&format!("text {label:?}")), "no {label}: {tree}");
    }
}

#[gpui::test]
fn the_undo_bar_names_each_change_of_a_pull_request_and_why_the_forge_refused_it(cx: &mut TestAppContext) {
    // Setup
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let change = |id: u32, action: &str, issue: Option<&str>, state: &str, reason: Option<&str>| {
        json!({ "id": format!("pull-request-{id}"), "work": "pr-12", "project": "acme/app", "pull_request": "#12", "issue": issue,
            "action": action, "state": state, "reason": reason, "undo_until": 0, "undo_ms": 8000 })
    };
    let mut values = fixture(false, props(), updates());
    values.insert(
        "pull_request_changes".into(),
        json!([
            change(1, "approvePullRequest", Some("#7"), "waiting", None),
            change(2, "sendBackPullRequest", None, "waiting", None),
            change(3, "approvePullRequest", None, "applying", None),
            change(4, "approvePullRequest", Some("#8"), "not_applied", Some("The pull request has new commits.")),
        ]),
    );

    // Execute
    let tree = describe_with_values(cx, &staged, "mods/undo", values, None).unwrap();

    // Assert
    for label in ["Approving #7", "Sending back #12", "Not applied. Approving #8: The pull request has new commits."] {
        assert!(tree.contains(&format!("text {label:?}")), "no {label}: {tree}");
    }
    assert!(!tree.contains("Approving #12"), "an approval that the daemon applies now can no longer be undone: {tree}");
}

#[gpui::test]
fn the_undo_bar_names_each_held_answer_and_offers_to_send_again_the_one_not_applied(cx: &mut TestAppContext) {
    // Setup
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let values = fixture(false, props(), updates());

    // Execute
    let tree = describe_with_values(cx, &staged, "mods/undo", values, None).unwrap();

    // Assert
    for label in [
        "Sending reply",
        "Approve: Add a dependency?",
        "Not applied. Refuse: Drop the cache?",
        "Revise: Spec for #7",
        "Acknowledge: Disk is full",
        "Clones: Which one?",
        "Dismiss: Old news",
        "Reminder: tomorrow morning",
        "Not applied. Reply: Late reply",
    ] {
        assert!(tree.contains(label), "no {label}: {tree}");
    }
    assert!(!tree.contains("Good news"), "a reaction other than dismiss has no bar: {tree}");
    for (button, bars) in [("\"Undo\"", 7), ("\"Send again\"", 2), ("\"Discard\"", 2)] {
        assert_eq!(tree.matches(button).count(), bars, "{button}: {tree}");
    }
}

/// Describes the Inbox page with one thread that has the fields of `more`.
fn describe_inbox_thread(cx: &mut TestAppContext, more: Value) -> String {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let mut thread = json!({
        "id": "thr-1", "board": "egregore", "title": "The item", "body": "", "author": "alice", "author_role": "servitor",
        "urgency": "normal", "status": "open", "parent_ref": "acme/app#7", "parent_kind": "issue", "tags": [],
        "created_at": 0, "updated_at": 0, "last_activity_at": 0, "unread": true, "message_count": 0, "unresolved_attachments": 1, "pinned": false,
        "dismissed_at": null, "attachments": [], "messages": [],
    });
    thread.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let mut values = fixture(false, json!({}), updates());
    values.insert("inbox_threads".into(), json!([thread]));
    describe_with_values(cx, &staged, "mods/inbox", values, None).unwrap()
}

#[gpui::test]
fn a_file_request_shows_its_path_and_every_line_of_its_change(cx: &mut TestAppContext) {
    // Setup
    let diff = ["@@ line 3", "-an old line", "+a new line", "+one more line"];
    let files = json!([{ "path": "docs/AGENTS.md", "reason": "It names the check.", "diff": diff },
                       { "path": "empty.txt", "reason": "", "diff": null }]);
    let request = json!({ "id": "att-1", "kind": "file_request", "verdict": null, "files": files });

    // Execute
    let tree = describe_inbox_thread(cx, json!({ "attachments": [request] }));

    // Assert
    for text in ["docs/AGENTS.md", "It names the check.", "empty.txt", "No content: approving writes nothing."] {
        assert!(tree.contains(text), "no {text}: {tree}");
    }
    for line in diff {
        assert!(tree.contains(line), "no {line}: {tree}");
    }
}

#[gpui::test]
fn an_issue_in_the_prose_of_a_thread_links_to_its_page_and_one_in_code_does_not(cx: &mut TestAppContext) {
    // Execute
    let tree = describe_inbox_thread(cx, json!({ "body": "Fixes #7, unlike #8 or `#7`." }));

    // Assert
    let linked = "Fixes [#7](https://github.com/acme/app/issues/7), unlike #8 or `#7`.";
    assert!(tree.contains(linked), "{tree}");
}

/// Describes the mod `entry` with `daemon()` giving `read`.
fn describe_with_daemon(cx: &mut TestAppContext, staged: &Staged, entry: &str, read: Value) -> String {
    let mut values = fixture(false, json!({}), updates());
    values.insert("checking".into(), json!(true));
    values.insert("daemon".into(), read);
    describe_with_values(cx, staged, entry, values, None).unwrap()
}

/// Returns the line of each daemon button: Stop, Play, and Pause.
fn daemon_buttons(tree: &str) -> [&str; 3] {
    ["stop", "play", "pause"].map(|name| {
        let id = format!("daemon-{name}\"");
        tree.lines().find(|line| line.contains(&id)).unwrap_or_else(|| panic!("no {name}: {tree}"))
    })
}

#[gpui::test]
fn the_daemon_button_of_the_current_state_is_filled_and_so_is_play_while_it_waits(cx: &mut TestAppContext) {
    // Setup
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let waiting = json!({ "id": "daemon-1", "from": "paused", "to": "polling", "undo_until": 0, "undo_ms": 8000 });
    let mut no_daemon = daemon_read("polling", 0, &Value::Null);
    no_daemon["running"] = json!(false);
    let cases = [
        (daemon_read("stopped", 0, &Value::Null), [true, false, false]),
        (daemon_read("polling", 0, &Value::Null), [false, true, false]),
        (daemon_read("paused", 0, &Value::Null), [false, false, true]),
        (daemon_read("paused", 0, &waiting), [false, true, false]),
        (no_daemon, [false; 3]),
    ];

    for (read, filled) in cases {
        // Execute
        let tree = describe_with_daemon(cx, &staged, "mods/daemon-buttons", read.clone());

        // Assert
        assert_eq!(daemon_buttons(&tree).map(|line| line.contains(" .bg[")), filled, "{read}: {tree}");
    }
}

#[gpui::test]
fn each_daemon_button_names_itself_and_its_effect_and_stop_counts_the_agents_left(cx: &mut TestAppContext) {
    // Setup
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let describe = |cx: &mut _, stopping| {
        describe_with_daemon(cx, &staged, "mods/daemon-buttons", daemon_read("stopped", stopping, &Value::Null))
    };

    // Execute
    let [rested, one, three] = [0, 1, 3].map(|stopping| describe(cx, stopping));

    // Assert
    for text in [
        "Stop: egregore changes nothing, and asks all agents to stop",
        "Play: egregore works, and stopped agents continue",
        "Pause: egregore changes nothing, and running agents finish their work",
    ] {
        assert!(rested.contains(text), "no {text}: {rested}");
    }
    assert!(!rested.contains("text \"0\""), "{rested}");
    assert!(one.contains("Stop: 1 agent is finishing its step") && one.contains("text \"1\""), "{one}");
    assert!(three.contains("Stop: 3 agents are finishing their step") && three.contains("text \"3\""), "{three}");
}

#[gpui::test]
fn the_undo_bar_names_each_change_of_the_daemon(cx: &mut TestAppContext) {
    // Setup
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let change = |to| json!({ "id": "daemon-1", "from": "paused", "to": to, "undo_until": 0, "undo_ms": 8000 });
    let mut two_asked = daemon_read("stopped", 1, &change("stopped"));
    two_asked["stopped"] = json!(1);
    let cases = [
        (daemon_read("paused", 0, &change("polling")), "Starting daemon"),
        (daemon_read("paused", 0, &change("paused")), "Paused daemon"),
        (daemon_read("stopped", 0, &change("stopped")), "Stopped daemon"),
        (daemon_read("stopped", 1, &change("stopped")), "Asked 1 agent to stop"),
        (two_asked, "Asked 2 agents to stop"),
    ];

    for (read, text) in cases {
        // Execute
        let tree = describe_with_daemon(cx, &staged, "mods/undo", read);

        // Assert
        assert!(tree.contains(&format!("\"{text}\"")), "no {text}: {tree}");
        assert_eq!(tree.matches("\"Undo\"").count(), 8, "one more than the held answers have: {tree}");
    }
}

#[gpui::test]
fn the_window_buttons_are_drawn_once_in_their_own_block_when_the_layout_has_one(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let icons = ["win-min.svg", "win-restore.svg", "win-close.svg"];
    for (look, drawn) in [(json!({"look":"pages"}), false), (json!({"look":"pages","part":"window-buttons"}), true)] {
        // Setup
        let mut values = fixture(true, look.clone(), updates());
        values.insert("checking".into(), json!(true));
        values.insert("window".into(), json!({"platform":"linux","buttons":true,"maximized":true}));

        // Execute
        let tree = describe_with_values(cx, &staged, "mods/sheet-tabs", values, None).unwrap();

        // Assert
        for icon in icons {
            assert_eq!(tree.contains(icon), drawn, "{icon} with {look}: {tree}");
        }
    }
}

#[gpui::test]
fn shipped_mods_other_than_win98_describe_no_rounded_corner_and_no_shadow(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let entries = staged.entries();
    let shown = entries.iter().filter(|entry| *entry != "mods/win98").map(|entry| (entry.as_str(), json!({}), None));
    let parts = [
        json!({"part":"top"}),
        json!({"part":"spaces"}),
        json!({"part":"agents"}),
        json!({"part":"foot"}),
        json!({"menu":"machines"}),
        json!({"menu":"space","space":"s1"}),
        json!({"menu":"usage","harness":"claude"}),
    ];
    let sidebar = parts.into_iter().map(|part| ("mods/sheet-side", part, None));
    let paged = ["top", "lists", "foot"]
        .into_iter()
        .map(|part| ("mods/sheet-side", json!({"part":part,"look":"pages"}), None))
        .chain([
            ("mods/sheet-tabs", json!({"look":"pages"}), None),
            ("mods/sheet-pane", json!({"part":"banner","pane":"p1"}), None),
        ]);
    let sections =
        ["look", "machines", "alerts"].into_iter().map(|section| ("frame/settings", json!({"section":section}), None));
    let pages = (1..=4).map(|page| ("frame/welcome", json!({}), Some(format!("this.page = {page};"))));
    let config =
        ["agents", "flow", "spec", "lints", "daemon", "skills", "templates", "placeholders", "decision", "keys"]
            .into_iter()
            .map(|page| ("mods/config", json!({}), Some(format!("this.readPlaces(); this.go(null, {page:?});"))));
    let adversarial = "this.readPlaces(); this.go('acme/app', 'adversarial');
        this.v.set('acme/app', ['adversarial_review', 'enabled'], true);
        this.v.set('acme/app', ['adversarial_review', 'pi', 'by'], 'random');
        this.v.set('acme/app', ['adversarial_review', 'random'], ['claude:', 'pi:kimi/latest']);";
    let adversarial = [("mods/config", json!({}), Some(adversarial.to_owned()))];
    let archons = [("aeon", "instructions"), ("aeon", "harness"), ("aeon", "triggers")]
        .into_iter()
        .chain(["instructions", "harness", "triggers", "limits", "access"].map(|part| ("docs", part)))
        .map(|(name, part)| {
            let open =
                format!("this.readPlaces(); this.v.addArchon(null, 'docs'); this.open({name:?}); this.show({part:?});");
            ("mods/archons", json!({}), Some(open))
        });
    for (entry, patch, setup) in
        shown.chain(config).chain(adversarial).chain(archons).chain(sidebar).chain(paged).chain(sections).chain(pages)
    {
        // Setup
        let mut p = props();
        p.as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());

        // Execute
        let tree = describe(cx, &staged, entry, true, p, updates(), setup.as_deref())
            .unwrap_or_else(|e| panic!("{entry} {patch}: {e:#}"));

        // Assert
        assert_eq!(tree.lines().find(|line| is_rounded_or_shadowed(line)), None, "{entry} {patch}");
    }
}

#[gpui::test]
fn pane_header_divider_faces_the_terminal(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for (position, reveal) in
        [("bottom", "always"), ("top", "always"), ("", "always"), ("bottom", "hover"), ("top", "hover")]
    {
        let mut values = fixture(true, props(), updates());
        values.insert(
            "layout".into(),
            json!({
                "id": "root", "type": "column", "children": [
                    {"id": "hidden", "type": "block", "hidden": true,
                     "content": {"tab": "active", "pane": {"header": {"position": "bottom"}}}},
                    {"id": "stack", "type": "stack", "active": "shown", "children": [
                        {"id": "inactive", "type": "block",
                         "content": {"tab": "active", "pane": {"header": {"position": "bottom"}}}},
                        {"id": "shown", "type": "block",
                         "content": {"tab": "active", "pane": {"header": {"position": position, "reveal": reveal}}}}
                    ]}
                ]
            }),
        );
        if position.is_empty() {
            values.get_mut("layout").unwrap()["children"][1]["children"][1]["content"]["pane"]["header"]
                .as_object_mut()
                .unwrap()
                .remove("position");
        }
        let tree = describe_with_values(cx, &staged, "mods/pane", values, None).unwrap();
        let head = tree.lines().find(|l| l.contains("pane-head-")).unwrap();
        let (edge, outside) = if position == "bottom" { ("t", "b") } else { ("b", "t") };
        assert!(head.contains(&format!(".border_{edge}[Number(1.0)]")), "{position}: {head}");
        assert!(!head.contains(&format!(".border_{outside}[")), "{position}: {head}");
    }
}

#[gpui::test]
fn check_materializes_retained_elements_in_a_rendered_view(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for body in [
        "v_flex().h(400).child(v_virtual_list('rows', 0, 28, (i) => 'a', () => { throw new Error('deferred rows ran'); }))",
        "v_flex().h(400).child(v_virtual_list('rows', 1, 28, (i) => 'a', () => { throw new Error('deferred rows ran'); }))",
        "div().w(100).h(50).left(10).transition('left', 200)",
        "div().w(100).h(50).transition('width', 200)",
        "div().w(100).h(50).left(10).spring('left')",
        "div().opacity(0.5).transition('opacity', 200)",
    ] {
        std::fs::write(staged.0.join("main.js"), format!(
            "import {{ View, div }} from 'gpui-kit'; import {{ v_flex, v_virtual_list }} from 'gpui-base'; export default class Demo extends View {{ render() {{ return {body}; }} }}"
        )).unwrap();
        let runtime = ShellRuntime::new_isolated().unwrap();
        let window = cx.add_window(|_, _| Empty);
        let description = window.update(cx, |_, window, cx| runtime.check(&staged.0, window, cx)).unwrap().unwrap();
        assert!(!description.is_empty(), "{body}");
        gpui::AnyWindowHandle::from(window).update(cx, |_, window, _| window.remove_window()).unwrap();
    }
}

#[gpui::test]
fn long_space_names_use_the_sidebar_width(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let name = "quarterly infrastructure cost review";
    let mut values = fixture(true, props(), updates());
    let spaces = values.get_mut("spaces").unwrap().as_array_mut().unwrap();
    spaces[0]["name"] = json!(name);
    // A worktree of the first space's repo, drawn nested under it.
    spaces.insert(1, json!({"id":"s3","index":2,"name":"portal rewrite","folder":"/fixture/portal","machine":null,"branch":null,"active":false,"status":"idle","tabs":[]}));
    // The remote space is on main in a repo named after it: its tail has nothing to show.
    let git = "this.git[JSON.stringify([null, '/fixture/project'])] = { name: 'herdr', branch: 'feature/rate-limiting', ahead: 0, behind: 0, repo: JSON.stringify([null, '/fixture/project/.git']), linked: false };
        this.git[JSON.stringify([null, '/fixture/portal'])] = { name: 'herdr', branch: 'portal-rewrite', ahead: 0, behind: 0, repo: JSON.stringify([null, '/fixture/project/.git']), linked: true };
        this.git[JSON.stringify(['remote', '/remote/project'])] = { name: 'remote', branch: 'main', ahead: 0, behind: 0, repo: JSON.stringify(['remote', '/remote/project/.git']), linked: false };";
    let tree = describe_with_values(cx, &staged, "mods/spaces", values, Some(git)).unwrap();
    let lines: Vec<&str> = tree.lines().collect();
    let text = lines.iter().position(|l| l.contains(&format!("text {name:?}"))).unwrap();
    let label = lines[text - 1];
    assert!(!label.contains(".max_w"), "a wider sidebar must show more of the name: {label}");
    assert!(!label.contains(".flex_shrink[Number(0.0)]"), "the name must give way when the row is full: {label}");
    assert!(label.contains(".min_w[Number(48.0)]"), "the name shrinks, but a short one stays readable: {label}");
    let tail = lines[text + 1..].iter().find(|l| l.contains(".justify_end")).unwrap();
    assert!(
        tail.contains(".flex_auto") && !tail.contains(".flex_1"),
        "the git tail must start from its text's width, so both sides give way in proportion: {tail}"
    );
    assert!(tail.contains(".min_w[Number(48.0)]"), "the git tail shrinks, but a short one stays readable: {tail}");
    let remote = lines.iter().position(|l| l.contains("text \"Remote\"")).unwrap();
    let empty = lines[remote + 1..].iter().find(|l| l.contains(".justify_end")).unwrap();
    assert!(empty.contains(".min_w[Number(0.0)]"), "an empty git tail must not take room from the name: {empty}");
    let icon = lines.iter().find(|l| l.contains("branch.svg")).expect("the worktree space is nested");
    assert!(icon.contains(".flex_none"), "a worktree's icon keeps its size while the name gives way: {icon}");
}

#[gpui::test]
fn rebuilt_machine_offers_connect_only_for_identity_mismatch(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for (state, why, offered) in [
        ("unreachable", "a different core answers there (\"new-id\")", true),
        ("unreachable", "connection refused", false),
        ("unreachable", "a different core answers there", false),
        ("connected", "a different core answers there (\"new-id\")", false),
    ] {
        let setup = format!(
            "this.machines = [{{name:'cloud', state:{}, why:{}, target:'host'}}]; this.folded.add('cloud');",
            json!(state),
            json!(why)
        );
        let tree = describe(cx, &staged, "mods/spaces", false, props(), updates(), Some(&setup)).unwrap();
        assert_eq!(tree.contains("machine-connect-cloud"), offered, "{state}/{why}: {tree}");
        assert_eq!(tree.contains("rebuilt ·"), offered, "{tree}");
        assert_eq!(
            tree.contains("This machine was rebuilt or replaced. Click to connect to the new one."),
            offered,
            "{tree}"
        );
        assert!(!tree.contains("machine-reconnect-"), "reconnect belongs in the machine row: {tree}");
    }
}

#[gpui::test]
fn machine_logout_warning_tracks_current_remote_state(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for state in ["false", "true", "null", "undefined"] {
        let setup = format!(
            "this.hosts = []; this.added = [{{name:'cloud', target:'host', keeps_running_after_logout:{state}, logout_linger_user:'-alice'}}];"
        );
        let tree = describe(cx, &staged, "mods/machine-add", false, props(), updates(), Some(&setup)).unwrap();
        assert_eq!(tree.contains("Agents on cloud stop when you disconnect"), state == "false", "{tree}");
        assert_eq!(tree.contains("ma-logout-copy-cloud"), state == "false", "{tree}");
        if state == "false" {
            assert!(tree.contains("sudo loginctl enable-linger -- -alice"), "{tree}");
        }
        let setup = format!(
            "this.machines = [{{name:'cloud', target:'host', state:'connected', keeps_running_after_logout:{state}}}];"
        );
        let tree = describe(cx, &staged, "mods/spaces", false, props(), updates(), Some(&setup)).unwrap();
        assert_eq!(tree.contains("machine-logout-cloud"), state == "false", "{tree}");
    }
}

#[gpui::test]
fn machine_picker_keeps_long_lists_scrollable(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let tree = describe(
        cx,
        &staged,
        "mods/machine-add",
        false,
        props(),
        updates(),
        Some("this.hosts = Array.from({length: 30}, (_, i) => ({alias: `host-${i}`, aliases: []}));"),
    )
    .unwrap();
    let scroll = tree.lines().find(|line| line.contains("ma-hosts")).unwrap();
    assert!(scroll.contains("overflow_y_scroll") && !scroll.contains("overflow_y_scrollbar"), "{tree}");
    assert!(scroll.contains(".min_h[Number(0.0)]"), "{tree}");
    assert!(tree.contains("ma-row-host-29"), "{tree}");
    assert_eq!(tree.matches(".flex_none").count(), 60, "rows must not shrink into the viewport: {tree}");
}

#[gpui::test]
fn machine_add_needing_input_keeps_the_picker_and_shows_instructions(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let calls = Rc::new(RefCell::new(Calls::default()));
    let policy = Policy::new().with_host_module(module(fixture(false, props(), updates()), calls.clone())).unwrap();
    let root = staged.wrapper("mods/machine-add", "this.typed = 'host'; this.add('host', cx);");
    let window = cx.add_window(|_, _| Empty);
    let mut session = window
        .update(cx, |_, window, cx| {
            DescriptionSession::load(ShellRuntime::new_isolated().unwrap(), root, policy, window, cx).unwrap()
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, window, cx| {
            let tree = session.describe(window, cx).unwrap();
            assert!(tree.contains("machine-add"), "{tree}");
            assert!(tree.contains("ma-message-host"), "{tree}");
            assert!(tree.contains("hc machine add host"), "{tree}");
            window.remove_window();
        })
        .unwrap();
    let calls = calls.borrow();
    assert!(calls.unexpected.is_empty(), "{:?}", calls.unexpected);
    assert!(
        !calls.effects.iter().any(|(name, _)| name == "openOverlay" || name == "closeOverlay"),
        "the picker stays open without a setup dialog"
    );
}

#[gpui::test]
fn palette_lists_the_entries_mods_declare_in_their_mod_json(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let probe = staged.0.join("mods/probe");
    std::fs::create_dir_all(&probe).unwrap();
    std::fs::write(probe.join("main.js"), "export default () => null;").unwrap();
    std::fs::write(probe.join("mod.json"), r#"{"place":"none","palette":[{"title":"Probe entry","command":"mod.open","args":{"name":"probe"},"words":"zebra"}]}"#).unwrap();
    let mut values = fixture(true, props(), updates());
    values.insert("appHome".into(), json!(staged.0.to_string_lossy()));
    let calls = Rc::new(RefCell::new(Calls::default()));
    let home = staged.0.join("login-home");
    std::fs::create_dir(&home).unwrap();
    let policy = Policy::new()
        .with_storage_path(staged.0.join("store-palette.json"))
        .with_capabilities(capabilities_at(home, staged.0.clone(), &["mods"]))
        .with_host_module(egregore_module(&values))
        .unwrap()
        .with_host_module(module(values, calls.clone()))
        .unwrap();
    let root = staged.wrapper("frame/palette", "this.query = 'zebra';");
    let window = cx.add_window(|_, _| Empty);
    let mut session = window
        .update(cx, |_, window, cx| {
            DescriptionSession::load(ShellRuntime::new_isolated().unwrap(), root, policy, window, cx).unwrap()
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, window, cx| {
            let tree = session.describe(window, cx).unwrap();
            assert!(tree.contains("Probe entry"), "{tree}");
            window.remove_window();
        })
        .unwrap();
    cx.run_until_parked();
    assert!(calls.borrow().unexpected.is_empty(), "{:?}", calls.borrow().unexpected);
}

#[gpui::test]
fn option_key_settings_are_only_shown_on_macos(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for platform in ["linux", "windows", "macos"] {
        let mut p = props();
        p["section"] = json!("keyboard");
        let mut values = fixture(true, p, updates());
        values.insert("window".into(), json!({"platform":platform}));
        let tree = describe_with_values(cx, &staged, "frame/settings", values, None).unwrap();
        for value in ["auto", "on", "off", "left", "right"] {
            assert_eq!(tree.contains(&format!("st-option-{value}")), platform == "macos", "{platform}: {tree}");
        }
        assert_eq!(tree.contains("st-s-keyboard"), platform == "macos", "{platform}: {tree}");
    }
}

#[gpui::test]
fn settings_sections_render(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let start = Instant::now();
    let staged = Staged::new();
    for section in ["look", "alerts"] {
        let mut p = props();
        p["section"] = json!(section);
        describe(cx, &staged, "frame/settings", true, p, updates(), None).unwrap();
    }
    eprintln!("settings cases: {:?}", start.elapsed());
}

#[gpui::test]
fn animated_images_advance_with_explicit_and_implicit_ids(cx: &mut TestAppContext) {
    use gpui::{
        Styled as _,
        http_client::{AsyncBody, FakeHttpClient, Response},
    };
    use image::{Delay, Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};
    use std::{sync::Arc, time::Duration};

    cx.update(herdr_shell::init);
    let mut bytes = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut bytes);
        for color in [[255, 0, 0, 255], [0, 255, 0, 255]] {
            encoder
                .encode_frame(Frame::from_parts(
                    RgbaImage::from_pixel(2, 2, Rgba(color)),
                    0,
                    0,
                    Delay::from_numer_denom_ms(20, 1),
                ))
                .unwrap();
        }
    }
    let (ready, waiting) = async_channel::unbounded::<()>();
    let client = FakeHttpClient::create(move |_| {
        let bytes = bytes.clone();
        let waiting = waiting.clone();
        async move {
            waiting.recv().await.unwrap();
            Ok(Response::builder().status(200).body(AsyncBody::from(bytes)).unwrap())
        }
    });
    cx.update(|cx| cx.set_http_client(client));
    let staged = Staged::new();
    for explicit in [false, true] {
        let runtime = ShellRuntime::new_isolated().unwrap();
        let url = format!("https://images.example/animation-{explicit}.gif");
        let source = format!(
            "import {{ View, image }} from 'gpui-kit'; export default class Demo extends View {{ render() {{ return image('{url}'){}.size(20); }} }}",
            if explicit { ".id('clip')" } else { "" }
        );
        std::fs::write(staged.0.join("main.js"), source).unwrap();
        let context = cx.add_empty_window();
        let view = context.update(|window, cx| {
            let root = runtime.try_load(&staged.0, window, cx).unwrap();
            root.read(cx).content().clone()
        });
        struct AnimationRoot(gpui::AnyView);
        impl gpui::Render for AnimationRoot {
            fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
                self.0.clone().cached(gpui::StyleRefinement::default().size_full())
            }
        }
        // Load while inactive, then tick frames explicitly so the executor can park.
        context.deactivate_window();
        let root = context.update(|window, cx| window.replace_root(cx, |_, _| AnimationRoot(view.clone())));
        context.run_until_parked();
        // A cached subtree must keep its pending load across an unrelated parent draw.
        context.update(|_, cx| root.update(cx, |_, cx| cx.notify()));
        context.run_until_parked();
        ready.try_send(()).unwrap();
        context.run_until_parked();
        let resource = gpui::Resource::Uri(url.into());
        let still: Arc<gpui::RenderImage> =
            context.update(|_, cx| cx.fetch_asset::<gpui::ImgResourceLoader>(&resource).unwrap().unwrap());
        assert_eq!(still.frame_count(), 1);
        let data = context
            .update(|window, _| window.displayed_images().into_iter().find(|image| image.frame_count() == 2))
            .unwrap();
        assert_eq!(data.as_bytes(0).unwrap().as_ptr(), still.as_bytes(0).unwrap().as_ptr());
        context.update(|window, cx| {
            window.replace_root(cx, |_, _| Empty);
            window.activate_window();
        });
        context.run_until_parked();
        context.update(|window, cx| {
            window.replace_root(cx, |_, _| AnimationRoot(view.clone()));
        });
        let draw = |context: &mut gpui::VisualTestContext| {
            context.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        draw(context);
        assert!(context.update(|window, _| window.is_window_active()));
        assert_eq!(data.frame_count(), 2);
        assert!(context.update(|window, _| window.has_image_frame_atlas_entry(&data, 0)));
        assert!(!context.update(|window, _| window.has_image_frame_atlas_entry(&data, 1)));
        // GPUI's image clock is wall time, not the test executor's clock.
        std::thread::sleep(Duration::from_millis(25));
        draw(context);
        assert!(
            context.update(|window, _| window.has_image_frame_atlas_entry(&data, 1)),
            "the next animation frame must paint (explicit id: {explicit})"
        );
        assert!(context.update(|window, _| window.has_image_frame_atlas_entry(&data, 0)));
        std::thread::sleep(Duration::from_millis(25));
        draw(context);
        assert!(context.update(|window, _| window.has_image_frame_atlas_entry(&data, 0)));
        assert!(context.update(|window, _| window.has_image_frame_atlas_entry(&data, 1)));
        context.update(|window, cx| {
            window.replace_root(cx, |_, _| Empty);
        });
        context.deactivate_window();
    }
}

#[gpui::test]
fn local_state_and_overlay_initial_descriptions(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let start = Instant::now();
    let staged = Staged::new();
    for page in 1..=4 {
        let tree =
            describe(cx, &staged, "frame/welcome", true, props(), updates(), Some(&format!("this.page = {page};")))
                .unwrap();
        let expected = [
            "egregore runs your terminals in the background",
            "Add your other machines",
            "Choose your panels",
            "Make it yours",
        ][page - 1];
        assert!(tree.contains(expected), "welcome page {page}: {tree}");
    }
    for query in ["settings", "no-such-command"] {
        let tree =
            describe(cx, &staged, "frame/palette", true, props(), updates(), Some(&format!("this.query = {query:?};")))
                .unwrap();
        // The query sits in a native text field; what the list shows tells it apart.
        let expected = if query == "settings" { "Settings" } else { "No match." };
        assert!(tree.contains(expected), "palette query {query}: {tree}");
    }
    // Reviewed overlay contract table, not extracted from arbitrary JS call sites.
    let scenarios = [
        ("mods/menu", json!({"tab":"pane","target":{"pane":"p1","terminal":"t1"}})),
        ("mods/menu", json!({"tab":"tab","target":{"id":"tab1","space":"s1"}})),
        ("mods/menu", json!({"tab":"space","target":{"id":"s1"}})),
        ("mods/prompt", json!({"machines":true})),
        ("mods/confirm", json!({"title":"Close space?","command":{"name":"space.close","args":{"id":"s1"}}})),
        ("mods/toast", json!({"title":"Done","body":"Build complete","level":"success","action":{"name":"app.help"}})),
        ("mods/peek", json!({"terminal":"t1"})),
        ("mods/peek", json!({"terminal":"missing"})),
        ("mods/worktree", json!({"space":"s1","action":"new"})),
        ("mods/worktree", json!({"space":"s1","action":"remove"})),
    ];
    let entries = staged.entries();
    for (entry, patch) in scenarios {
        assert!(entries.iter().any(|e| e == entry), "orphan scenario: {entry}");
        let mut p = props();
        p.as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());
        let tree = describe(cx, &staged, entry, true, p, updates(), None).unwrap();
        if patch["tab"] == "pane" {
            let at = |label: &str| tree.find(label).unwrap_or_else(|| panic!("{label} missing: {tree}"));
            assert!(at("Rename") < at("Split right"), "Rename leads the pane menu: {tree}");
        }
    }
    eprintln!("18 local-state/overlay cases, each twice: {:?}", start.elapsed());
}

#[gpui::test]
fn duplicate_element_negative_control(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let dir = staged.0.join("negative");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("main.js"), "import { View, div } from 'gpui-kit'; export default class Bad extends View { render() { const child = div().child('reused'); return div().child(div().child(child)).child(div().child(child)); } }").unwrap();
    let error = describe(cx, &staged, "negative", false, props(), updates(), None).unwrap_err();
    assert!(format!("{error:#}").contains("already added to a parent"), "{error:#}");
}

#[gpui::test]
fn shipped_layouts_and_keys(cx: &mut gpui::TestAppContext) {
    let staged = Staged::new();
    let mods: BTreeSet<_> =
        staged.entries().into_iter().filter_map(|p| p.strip_prefix("mods/").map(str::to_owned)).collect();
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("defaults/layouts");
    let mut layouts = BTreeSet::new();
    fn references(v: &Value, mods: &BTreeSet<String>) {
        match v {
            Value::Object(o) => {
                if let Some(Value::String(name)) = o.get("mod") {
                    assert!(mods.contains(name), "unknown layout mod {name}");
                }
                for v in o.values() {
                    references(v, mods);
                }
            }
            Value::Array(a) => {
                for v in a {
                    references(v, mods);
                }
            }
            _ => {}
        }
    }
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        serde_json::from_str::<Node>(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        references(&serde_json::from_str::<Value>(&text).unwrap(), &mods);
        layouts.insert(path.file_stem().unwrap().to_str().unwrap().to_owned());
    }
    assert_eq!(layouts, crate::window::shipped_layouts().into_iter().map(str::to_owned).collect());
    let mod_commands = ["ribbon.next"];
    for text in [include_str!("../../defaults/keys.json"), include_str!("../../defaults/keys.macos.json")] {
        cx.read(|cx| crate::keys::parse(text, cx)).unwrap();
        let sections: BTreeMap<String, BTreeMap<String, String>> = serde_json::from_str(text).unwrap();
        for bindings in sections.values() {
            for action in bindings.values() {
                let name = action.split(':').next().unwrap();
                if let Some(command) = crate::commands::find(name) {
                    let args = match action.split_once(':') {
                        Some((_, value)) => {
                            assert!(!command.args.is_empty(), "unexpected shipped key argument {action}");
                            crate::commands::shorthand(command, value)
                        }
                        None => Value::Null,
                    };
                    crate::commands::validate_args(command, &args).unwrap();
                    assert!(
                        crate::commands::missing(command, &args).is_none(),
                        "missing shipped key argument {action}"
                    );
                }
                assert!(
                    action == "terminal"
                        || action.starts_with("send:")
                        || crate::commands::COMMANDS.iter().any(|c| c.name == name)
                        || (mod_commands.contains(&name) && mods.contains(name.split('.').next().unwrap())),
                    "unknown shipped key action {action}"
                );
            }
        }
    }
}

#[gpui::test]
fn picker_scrolls_the_selection_into_view(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let mut values = fixture(true, props(), updates());
    let tabs: Vec<Value> = (1..=12)
        .map(|i| json!({"id":format!("tab{i}"),"index":i,"name":format!("Task {i}"),"active":i==1,"status":"done","panes":1,"zoomed":false,"settled":false,"settled_at":null,"changed_at":null,"working_since":null}))
        .collect();
    values.insert("spaces".into(), json!([
        {"id":"s1","index":1,"name":"Local","folder":"/fixture/project","machine":null,"branch":"main","active":true,"status":"working","tabs":tabs}
    ]));
    // Selecting the last row (with the arrows) must scroll it into the visible 320px.
    let tree = describe_with_values(cx, &staged, "mods/picker", values, Some("this.at = 999; cx.notify();")).unwrap();
    let top =
        tree.lines().find(|l| l.contains("pk-space-here")).unwrap_or_else(|| panic!("selected row missing: {tree}"));
    let px: f64 = top
        .split(".top[Number(")
        .nth(1)
        .unwrap_or_else(|| panic!("selected row must be placed inside the scrolled list: {tree}"))
        .split(")")
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(px <= 320.0 - 32.0, "selected row at {px}px is below the visible list: {tree}");
}

#[gpui::test]
fn status_bar_shows_the_real_palette_key(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let mut bound = fixture(true, props(), updates());
    bound.insert("keys".into(), json!([{"section":"global","keys":"ctrl-p","action":"app.palette"}]));
    let tree = describe_with_values(cx, &staged, "mods/workspace-status", bound, None).unwrap();
    assert!(tree.contains("Ctrl P  commands"), "hint must show the real binding: {tree}");
    assert!(!tree.contains("⇧ P"), "stale hardcoded hint: {tree}");

    let mut unbound = fixture(true, props(), updates());
    unbound.insert("keys".into(), json!([{"section":"global","keys":"ctrl-k","action":"app.help"}]));
    let tree = describe_with_values(cx, &staged, "mods/workspace-status", unbound, None).unwrap();
    assert!(tree.contains("text \"commands\""), "unbound hint still offers commands without inventing a key: {tree}");
}

#[gpui::test]
fn settings_machines_shows_wsl_distros_on_windows(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let mut p = props();
    p["section"] = json!("machines");
    let mut values = fixture(true, p, updates());
    values.insert("unavailableLayoutOptions".into(), json!({}));
    values.get_mut("window").unwrap()["platform"] = json!("windows");
    let calls = Rc::new(RefCell::new(Calls::default()));
    let policy = Policy::new().with_host_module(module(values, calls.clone())).unwrap();
    let root = staged.wrapper(
        "frame/settings",
        "this.picking = 'wsl'; cx.spawn(async (cx) => { await this.loadMachines(); this.selectWsl('Debian', cx); });",
    );
    let window = cx.add_window(|_, _| Empty);
    let mut session = window
        .update(cx, |_, window, cx| {
            DescriptionSession::load(ShellRuntime::new_isolated().unwrap(), root, policy, window, cx).unwrap()
        })
        .unwrap();
    cx.run_until_parked();
    let tree = window
        .update(cx, |_, window, cx| {
            let tree = session.describe(window, cx).unwrap();
            window.remove_window();
            tree
        })
        .unwrap();
    assert!(calls.borrow().unexpected.is_empty(), "{:?}", calls.borrow().unexpected);
    assert!(tree.contains("st-wsl-button"), "WSL dropdown button must render on This computer: {tree}");
    // The hint only appears once settings.json accepted the choice (save sets person.wsl).
    assert!(
        tree.contains("Restart to switch to Debian"),
        "the chosen distro must be saved and offered a restart: {tree}"
    );

    assert!(tree.contains("st-wsl-restart"), "the pending choice must offer Restart: {tree}");

    // Opening the dropdown lists Windows, Ubuntu, and Debian (excluding docker-desktop).
    let mut p3 = props();
    p3["section"] = json!("machines");
    let mut values3 = fixture(true, p3, updates());
    values3.insert("unavailableLayoutOptions".into(), json!({}));
    values3.get_mut("window").unwrap()["platform"] = json!("windows");
    let calls3 = Rc::new(RefCell::new(Calls::default()));
    let policy3 = Policy::new().with_host_module(module(values3, calls3.clone())).unwrap();
    let root3 = staged.wrapper("frame/settings", "this.picking = 'wsl';");
    let window3 = cx.add_window(|_, _| Empty);
    let mut session3 = window3
        .update(cx, |_, window, cx| {
            DescriptionSession::load(ShellRuntime::new_isolated().unwrap(), root3, policy3, window, cx).unwrap()
        })
        .unwrap();
    cx.run_until_parked();
    let tree3 = window3
        .update(cx, |_, window, cx| {
            let tree = session3.describe(window, cx).unwrap();
            window.remove_window();
            tree
        })
        .unwrap();
    assert!(calls3.borrow().unexpected.is_empty(), "{:?}", calls3.borrow().unexpected);
    assert!(
        tree3.contains("Popup \"st-wsl-popover\"") && tree3.contains("@trigger") && tree3.contains("@content"),
        "dropdown must open in an anchored Popup attached to its trigger button: {tree3}"
    );
    assert!(tree3.contains("st-wsl-list"), "dropdown list must render when picking='wsl': {tree3}");
    let list_line = tree3.lines().find(|l| l.contains("st-wsl-list")).unwrap();
    assert!(!list_line.contains(".w_full"), "dropdown popover must not stretch w_full: {list_line}");
    assert!(tree3.contains("st-wsl-windows"), "Windows option must render: {tree3}");
    assert!(
        tree3.contains("st-wsl-Ubuntu") && tree3.contains("Ubuntu (WSL)"),
        "Ubuntu (WSL) option must render: {tree3}"
    );
    assert!(
        tree3.contains("st-wsl-Debian") && tree3.contains("Debian (WSL)"),
        "Debian (WSL) option must render: {tree3}"
    );
    assert!(!tree3.contains("docker-desktop"), "docker-desktop must be filtered out: {tree3}");

    // A saved but not yet applied choice keeps the picker and the active connection visible.
    let mut p4 = props();
    p4["section"] = json!("machines");
    let mut values4 = fixture(true, p4, updates());
    values4.get_mut("window").unwrap()["platform"] = json!("windows");
    let tree4 = describe_with_values(
        cx,
        &staged,
        "frame/settings",
        values4,
        Some("this.wslDistros = ['Ubuntu']; this.person.wsl = 'Ubuntu';"),
    )
    .unwrap();
    assert!(tree4.contains("Restart to switch to Ubuntu"), "pending distro must be explicit: {tree4}");
    assert!(
        tree4.contains("st-wsl-button") && tree4.contains("Ubuntu (WSL)"),
        "selector must show the saved choice: {tree4}"
    );
    assert!(tree4.contains("Connected · hc"), "active connection must remain visible: {tree4}");
    let mut local_lines = tree4.lines().skip_while(|line| !line.contains("st-local-machine"));
    let local_row = local_lines.next().expect("This computer row");
    let indent = local_row.len() - local_row.trim_start().len();
    let local =
        local_lines.take_while(|line| line.len() - line.trim_start().len() > indent).collect::<Vec<_>>().join("\n");
    assert!(
        local.contains(".w[Number(7.0)] .h[Number(7.0)]"),
        "This computer's status dot must remain visible: {local}"
    );
}

#[gpui::test]
fn settings_wsl_list_error_keeps_selected_or_active_picker(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    for active in [false, true] {
        let mut p = props();
        p["section"] = json!("machines");
        let mut values = fixture(true, p, updates());
        values.get_mut("window").unwrap()["platform"] = json!("windows");
        values.get_mut("settings").unwrap()["wsl"] = if active { json!("Ubuntu") } else { Value::Null };
        let setup = format!(
            "this.wslDistros = []; this.person.wsl = {}; this.wslListError = \"Couldn't list WSL distros: unavailable\";",
            if active { "null" } else { "'Ubuntu'" }
        );
        let tree = describe_with_values(cx, &staged, "frame/settings", values, Some(&setup)).unwrap();
        assert!(tree.contains("Couldn't list WSL distros: unavailable"), "list failure must be visible: {tree}");
        assert!(tree.contains("st-wsl-button"), "selected or active WSL must keep the picker: {tree}");
    }
}

#[gpui::test]
fn settings_wsl_distinguishes_active_and_pending_distros(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let mut p = props();
    p["section"] = json!("machines");
    let mut values = fixture(true, p, updates());
    values.get_mut("window").unwrap()["platform"] = json!("windows");
    values.get_mut("settings").unwrap()["wsl"] = json!("Ubuntu");
    values.get_mut("updates").unwrap()["core"]["version"] = Value::Null;
    let tree = describe_with_values(
        cx,
        &staged,
        "frame/settings",
        values,
        Some("this.wslDistros = ['Ubuntu', 'Debian']; this.person.wsl = 'Debian';"),
    )
    .unwrap();
    assert!(tree.contains("WSL (Ubuntu)"), "active distro remains Ubuntu until restart: {tree}");
    assert!(
        tree.contains("Restart to switch to Debian"),
        "pending distro must be explicit even before core version arrives: {tree}"
    );
    assert!(tree.contains("st-wsl-restart"), "restart must not depend on the core version check: {tree}");
}

#[gpui::test]
fn status_bar_counts_agents_in_the_singular_and_the_plural(cx: &mut TestAppContext) {
    cx.update(herdr_shell::init);
    let staged = Staged::new();
    let agent = |n: u32| json!({"address":format!("t{n}"),"pane":format!("p{n}"),"space":"s1","space_name":"Local","tab":"tab1","tab_index":1,"tab_name":"Build","status":"blocked","app":"pi","program":null,"title":"Build","seq":n,"focused":n==1});

    let mut one = fixture(true, props(), updates());
    one.insert("agents".into(), json!([agent(1)]));
    let tree = describe_with_values(cx, &staged, "mods/workspace-status", one, None).unwrap();
    assert!(tree.contains("1 agent") && !tree.contains("1 agents"), "one agent is singular: {tree}");
    assert!(tree.contains("1 needs you"), "one blocked agent needs you: {tree}");

    let mut two = fixture(true, props(), updates());
    two.insert("agents".into(), json!([agent(1), agent(2)]));
    let tree = describe_with_values(cx, &staged, "mods/workspace-status", two, None).unwrap();
    assert!(tree.contains("2 agents"), "two agents are plural: {tree}");
    assert!(tree.contains("2 need you") && !tree.contains("2 needs you"), "two blocked agents need you: {tree}");
}
