use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use serde_json::{Value, json};

use super::{Change, Plan, plan};
use crate::changed_lines::LineKind;
use crate::edit::Step;
use crate::places::MachineFiles;

const MACHINE: &str = "\
# How often the daemon polls.
poll_interval_secs = 300 # seconds

[harnesses.claude]
daytime_slots = 1
nighttime_slots = 2

# First choice.
[[role_slots]]
role = \"spec\"
harness = \"claude\"
model = \"one\" # fast
daytime_slots = 1
nighttime_slots = 1

# Second choice.
[[role_slots]]
role = \"spec\"
harness = \"claude\"
model = \"two\"
daytime_slots = 1
nighttime_slots = 1

[projects.\"acme/app\"]
";

const MANIFEST: &str = "\
# The app.
default_branch = \"main\"

[review]
max_diff_lines = 500 # the operator reads this many
size_exclude = [
  \"*.lock\", # generated
  \"docs/\",
]
";

const RULE: &str = "instructions: Is it?\ncriteria:\n  a: One. # first\n  b: Two.\nstarts_on: [a]\n";
const ARCHON: &str = "# Tends the docs.\neffort = \"low\" # cheap\n\n[schedule]\n# Early.\ndaily_hours = [9]\n";
const LINT: &str = "instructions: Is it?\ncriteria:\n  a: One.\nmerges_on: [a]\n";

/// A machine config and one project, in a directory of their own.
pub(super) struct Setup {
    pub(super) machine: MachineFiles,
    pub(super) root: PathBuf,
}

impl Setup {
    pub(super) fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("egregore-changes-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        let root = dir.join("app");
        fs::create_dir_all(&root).expect("scratch directory");
        let root = fs::canonicalize(root).expect("canonical root");
        let config = root.parent().expect("parent").join("config.toml");
        write(&config, &format!("{MACHINE}path = {root:?}\n"));
        write(&root.join(".agents/egregore.toml"), MANIFEST);
        write(&root.join(".agents/classifiers/issues/scope.yml"), RULE);
        Self { machine: MachineFiles { config, home: dir.join("home") }, root }
    }

    fn manifest(&self) -> PathBuf {
        self.root.join(".agents/egregore.toml")
    }

    fn rule(&self) -> PathBuf {
        self.root.join(".agents/classifiers/issues/scope.yml")
    }

    pub(super) fn plan(&self, changes: &[Change]) -> Plan {
        plan(&self.machine, changes).expect("plans")
    }
}

pub(super) fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("directory");
    fs::write(path, text).expect("file");
}

pub(super) fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("file")
}

pub(super) fn set(path: &Path, key: Value, value: Value) -> Change {
    let key: Vec<Step> = serde_json::from_value(key).expect("key");
    Change::Value { path: path.to_path_buf(), key, value: (!value.is_null()).then_some(value) }
}

pub(super) fn text(path: &Path, text: Option<&str>) -> Change {
    Change::Text { path: path.to_path_buf(), text: text.map(str::to_owned) }
}

pub(super) fn before(plan: &Plan) -> BTreeMap<PathBuf, Option<String>> {
    plan.files.iter().map(|file| (file.path.clone(), file.before.clone())).collect()
}

pub(super) fn undo(plan: &Plan) -> (Vec<Change>, BTreeMap<PathBuf, Option<String>>) {
    let changes = plan.files.iter().map(|file| text(&file.path, file.before.as_deref())).collect();
    (changes, plan.files.iter().map(|file| (file.path.clone(), file.after.clone())).collect())
}

pub(super) fn refusals(plan: &Plan) -> Vec<(Option<usize>, &str)> {
    plan.refusals.iter().map(|refusal| (refusal.change, refusal.reason.as_str())).collect()
}

#[test]
fn changes_to_several_files_are_written_together_and_keep_every_comment() {
    // Setup
    let setup = Setup::new("together");
    let manifest = setup.manifest();
    let changes = [
        set(&setup.machine.config, json!(["poll_interval_secs"]), json!(60)),
        set(&manifest, json!(["review", "max_diff_lines"]), json!(900)),
        set(&manifest, json!(["review", "size_exclude"]), json!(["*.lock", "docs/", "*.svg"])),
        set(&setup.rule(), json!(["criteria", "b"]), json!("Three.")),
    ];

    // Execute
    let plan = setup.plan(&changes);
    plan.write(&before(&plan)).expect("writes");

    // Assert
    assert!(read(&setup.machine.config).contains("# How often the daemon polls.\npoll_interval_secs = 60 # seconds\n"));
    let tables = |file: usize| plan.files[file].lines.iter().filter(|line| line.kind == LineKind::Table).count();
    assert_eq!(
        plan.files.iter().map(|file| file.path.as_path()).position(|path| path == manifest).map(tables),
        Some(1)
    );
    let expected = MANIFEST.replace("= 500 #", "= 900 #").replace("  \"docs/\",\n", "  \"docs/\",\n  \"*.svg\",\n");
    assert_eq!(read(&manifest), expected);
    assert_eq!(read(&setup.rule()), RULE.replace("b: Two.", "b: >-\n    Three."));
}

#[test]
fn list_entries_are_added_changed_and_removed_by_their_position_in_the_file_as_read() {
    // Setup
    let setup = Setup::new("entries");
    let slot = json!({"role": "spec", "harness": "claude", "model": "three", "daytime_slots": 1, "nighttime_slots": 1});
    let changes = [
        set(&setup.machine.config, json!(["role_slots", 0]), Value::Null),
        set(&setup.machine.config, json!(["role_slots", 1, "model"]), json!("changed")),
        set(&setup.machine.config, json!(["role_slots", 2]), slot),
    ];

    // Execute
    let plan = setup.plan(&changes);

    // Assert
    assert_eq!(refusals(&plan), []);
    let after = plan.files[0].after.as_deref().expect("file");
    let models: Vec<&str> = after.lines().filter(|line| line.starts_with("model")).collect();
    assert_eq!(models, ["model = \"changed\"", "model = \"three\""]);
    assert!(after.contains("# Second choice.\n[[role_slots]]"), "{after}");
}

#[test]
fn a_refused_change_is_named_and_no_file_is_written() {
    // Setup
    let setup = Setup::new("refused");
    let changes = [
        set(&setup.machine.config, json!(["poll_interval_secs"]), json!(60)),
        set(&setup.manifest(), json!(["review", "max_diff_lines"]), json!("many")),
        set(&setup.manifest(), json!(["default_branch"]), json!("trunk")),
    ];

    // Execute
    let plan = setup.plan(&changes);
    let written = plan.write(&before(&plan));

    // Assert
    assert_eq!(plan.refusals.iter().map(|refusal| refusal.change).collect::<Vec<_>>(), [Some(1)]);
    assert!(plan.refusals[0].reason.contains("max_diff_lines"), "{:?}", plan.refusals);
    assert!(written.is_err());
    assert_eq!(read(&setup.manifest()), MANIFEST);
    assert!(read(&setup.machine.config).contains("= 300"));
}

#[test]
fn every_refused_change_is_named_and_changes_that_need_each_other_are_not() {
    // Setup
    let setup = Setup::new("several");
    let manifest = setup.manifest();
    let changes = [
        set(&manifest, json!(["forge", "kind"]), json!("forgejo")),
        set(&manifest, json!(["forge", "host"]), json!("git.example.com")),
        set(&manifest, json!(["review", "max_diff_lines"]), json!("many")),
        set(&manifest, json!(["default_branch"]), json!("")),
    ];

    // Execute
    let plan = setup.plan(&changes);

    // Assert
    assert_eq!(plan.refusals.iter().map(|refusal| refusal.change).collect::<Vec<_>>(), [Some(2), Some(3)]);
}

#[test]
fn a_default_that_does_not_load_is_refused() {
    // Setup
    let setup = Setup::new("defaults");
    let key = json!(["defaults", "forge", "kind"]);

    // Execute
    let plan = setup.plan(&[set(&setup.machine.config, key, json!("forgejo"))]);

    // Assert
    assert_eq!(plan.refusals.len(), 1, "{:?}", plan.refusals);
    assert_eq!(plan.refusals[0].change, Some(0));
}

#[test]
fn a_project_that_already_does_not_load_blocks_no_change() {
    // Setup
    let setup = Setup::new("broken");
    write(&setup.manifest(), "[review]\nmax_diff_lines = \"many\"\n");
    let key = json!(["defaults", "review", "max_diff_lines"]);

    // Execute
    let plan = setup.plan(&[set(&setup.machine.config, key, json!(900))]);

    // Assert
    assert_eq!(refusals(&plan), []);
}

#[test]
fn a_file_that_changed_since_it_was_seen_stops_the_whole_save() {
    // Setup
    let setup = Setup::new("seen");
    let changes = [
        set(&setup.machine.config, json!(["poll_interval_secs"]), json!(60)),
        set(&setup.manifest(), json!(["default_branch"]), json!("trunk")),
    ];
    let seen = before(&setup.plan(&changes));
    write(&setup.manifest(), "default_branch = \"other\"\n");

    // Execute
    let written = setup.plan(&changes).write(&seen);

    // Assert
    assert!(written.expect_err("refuses").to_string().contains("changed since you opened it"));
    assert!(read(&setup.machine.config).contains("= 300"));
    assert_eq!(read(&setup.manifest()), "default_branch = \"other\"\n");
}

#[test]
fn a_write_that_fails_gives_the_files_before_it_their_old_text_back() {
    // Setup
    let setup = Setup::new("restore");
    let changes = [
        set(&setup.machine.config, json!(["poll_interval_secs"]), json!(60)),
        text(&setup.root.join("AGENTS.md"), Some("New.\n")),
        text(&setup.rule(), None),
        text(&setup.root.join(".agents/classifiers/issues/other.yml"), Some(RULE)),
    ];
    let mut plan = setup.plan(&changes);
    let seen = before(&plan);
    // The second deletion of one file fails, after every other file is written.
    let deletion = plan.files.iter().find(|file| file.after.is_none()).cloned().expect("deletion");
    plan.files.push(deletion);

    // Execute
    let written = plan.write(&seen);

    // Assert
    let message = written.expect_err("refuses").to_string();
    assert!(message.ends_with("; no file changed"), "{message}");
    assert!(read(&setup.machine.config).contains("= 300"));
    assert!(!setup.root.join("AGENTS.md").exists());
    assert!(!setup.root.join(".agents/classifiers/issues/other.yml").exists());
    assert_eq!(read(&setup.rule()), RULE);
}

#[cfg(unix)]
#[test]
fn a_config_behind_a_link_stays_behind_it() {
    // Setup
    let setup = Setup::new("link");
    let target = setup.root.with_file_name("dotfile.toml");
    fs::rename(&setup.machine.config, &target).expect("move");
    std::os::unix::fs::symlink(&target, &setup.machine.config).expect("link");
    let plan = setup.plan(&[set(&setup.machine.config, json!(["poll_interval_secs"]), json!(60))]);

    // Execute
    plan.write(&before(&plan)).expect("writes");

    // Assert
    assert_eq!(fs::read_link(&setup.machine.config).expect("still a link"), target);
    assert!(read(&target).contains("poll_interval_secs = 60 # seconds"));
}

#[test]
fn the_last_rule_of_a_step_stays_while_a_judge_reads_it() {
    // Setup
    let setup = Setup::new("last-rule");
    let delete = text(&setup.rule(), None);
    let off = set(&setup.manifest(), json!(["classifier", "backend"]), json!("none"));

    // Execute
    let judged = setup.plan(std::slice::from_ref(&delete));
    let unjudged = setup.plan(&[delete.clone(), off]);
    let off_everywhere = set(&setup.machine.config, json!(["defaults", "classifier", "backend"]), json!("none"));
    let unjudged_by_default = setup.plan(&[off_everywhere, delete]);

    // Assert
    assert!(judged.refusals[0].reason.starts_with("no .yml classifiers found in "), "{:?}", judged.refusals);
    assert_eq!(refusals(&unjudged), []);
    assert_eq!(refusals(&unjudged_by_default), []);
}

#[test]
fn the_folder_of_the_lints_goes_with_the_last_lint() {
    // Setup
    let setup = Setup::new("last-lint");
    let lint = setup.root.join(".agents/lints/names.yml");
    write(&lint, LINT);
    let other = setup.root.join(".agents/lints/other.yml");
    write(&other, LINT);
    let delete = |lint: &Path| {
        let plan = setup.plan(&[text(lint, None)]);
        plan.write(&before(&plan)).expect("writes");
    };

    // Execute
    delete(&lint);
    let stays_with_another = other.exists();
    delete(&other);

    // Assert
    assert!(stays_with_another);
    assert!(!setup.root.join(".agents/lints").exists());
}

#[test]
fn a_file_outside_the_configuration_is_refused() {
    // Setup
    let setup = Setup::new("outside");
    fs::create_dir_all(setup.root.join("vendor/.git")).expect("inner repository");
    let outside = [
        setup.root.join("src/main.rs"),
        setup.root.join(".agents/lints/../../../config.yml"),
        setup.root.join(".agents/lints/deep/names.yml"),
        setup.root.join("vendor/AGENTS.md"),
        setup.root.join(".github/notes.md"),
        setup.root.join(".github/ISSUE_TEMPLATE/config.yml"),
        setup.root.join("src/pull_request_template.md"),
        setup.root.with_file_name("AGENTS.md"),
    ];

    for path in outside {
        // Execute
        let plan = setup.plan(&[text(&path, Some(LINT))]);

        // Assert
        assert!(plan.refusals[0].reason.contains("not part of the configuration"), "{}", path.display());
        assert!(plan.files.is_empty());
    }
}

#[test]
fn a_template_is_saved_for_a_project_and_for_the_machine() {
    // Setup
    let setup = Setup::new("templates");
    let project = setup.root.join(".github/pull_request_template.md");
    let machine = setup.machine.config.with_file_name("templates").join("snag.md");
    let changes = [text(&project, Some("# Why\n")), text(&machine, Some("{{summary}}\n"))];

    // Execute
    let plan = setup.plan(&changes);
    plan.write(&before(&plan)).expect("write");

    // Assert
    assert_eq!((read(&project), read(&machine)), ("# Why\n".to_owned(), "{{summary}}\n".to_owned()));
}

#[test]
fn an_issue_template_is_added_and_another_deleted_in_one_save() {
    // Setup
    let setup = Setup::new("issue-templates");
    let folder = setup.root.join(".github/ISSUE_TEMPLATE");
    let (old, new) = (folder.join("old.md"), folder.join("new.md"));
    write(&old, "# Old\n");

    // Execute
    let plan = setup.plan(&[text(&new, Some("# New\n")), text(&old, None)]);
    let planned = plan.places(&setup.machine, &[]).expect("places").remove(1).issue_templates.expect("a project's");
    plan.write(&before(&plan)).expect("write");

    // Assert
    assert_eq!(planned.files.iter().map(|file| &file.path).collect::<Vec<_>>(), [&new]);
    assert_eq!(read(&new), "# New\n");
    assert!(!old.exists());
}

#[test]
fn an_issue_template_that_links_out_of_the_project_is_refused() {
    // Setup
    let setup = Setup::new("issue-template-link");
    let secret = setup.root.with_file_name("secret.md");
    write(&secret, "secret");
    let template = setup.root.join(".github/ISSUE_TEMPLATE/bug.md");
    fs::create_dir_all(template.parent().expect("parent")).expect("directory");
    std::os::unix::fs::symlink(&secret, &template).expect("link");

    // Execute
    let plan = setup.plan(&[text(&template, Some("# Bug\n"))]);

    // Assert
    assert_eq!((plan.refusals.len(), plan.files.len()), (1, 0));
    assert_eq!(read(&secret), "secret");
}

#[test]
fn a_template_that_links_out_of_the_project_is_refused() {
    // Setup
    let setup = Setup::new("template-link");
    let secret = setup.root.with_file_name("secret.md");
    write(&secret, "secret");
    let template = setup.root.join(".agents/templates/comment-signature.md");
    fs::create_dir_all(template.parent().expect("parent")).expect("directory");
    std::os::unix::fs::symlink(&secret, &template).expect("link");

    // Execute
    let plan = setup.plan(&[text(&template, Some("By {{model}}"))]);

    // Assert
    assert_eq!((plan.refusals.len(), plan.files.len()), (1, 0));
    assert_eq!(read(&secret), "secret");
}

#[test]
fn a_new_project_takes_its_manifest_in_the_same_plan() {
    // Setup
    let setup = Setup::new("new-project");
    let root = setup.root.with_file_name("other");
    fs::create_dir_all(&root).expect("checkout");
    let changes = [
        set(&setup.machine.config, json!(["projects", "acme/other", "path"]), json!(root)),
        text(&root.join(".agents/egregore.toml"), Some("")),
    ];

    // Execute
    let plan = setup.plan(&changes);
    let places = plan.places(&setup.machine, &[]).expect("places");

    // Assert
    assert_eq!(refusals(&plan), []);
    let projects: Vec<_> = places.iter().filter_map(|place| place.project.as_deref()).collect();
    assert_eq!(projects, ["acme/app", "acme/other"]);
}

#[test]
fn a_table_is_set_from_its_toml_text() {
    // Setup
    let setup = Setup::new("table");
    let key = serde_json::from_value(json!(["agents", "spec", "claude", "settings"])).expect("key");
    let change = |toml: &str| Change::Table { path: setup.manifest(), key: Clone::clone(&key), toml: toml.to_owned() };

    // Execute
    let set = setup.plan(&[change("theme = \"dark\"\n[enabledPlugins]\nx = true\n")]);
    let refused = setup.plan(&[change("theme =")]);

    // Assert
    let after: toml::Table = toml::from_str(set.files[0].after.as_deref().expect("file")).expect("toml");
    let settings = after["agents"]["spec"]["claude"]["settings"].to_string();
    assert_eq!(settings.parse::<toml::Value>().expect("table")["enabledPlugins"]["x"].as_bool(), Some(true));
    assert!(refused.refusals[0].reason.contains("not valid TOML"), "{:?}", refused.refusals);
}

#[test]
fn a_change_never_shows_its_value_in_a_log() {
    // Setup
    let change = set(Path::new("/config.toml"), json!(["a"]), json!("hush"));

    // Execute
    let shown = format!("{change:?} {:?}", text(Path::new("/a"), Some("hush")));

    // Assert
    assert!(!shown.contains("hush"), "{shown}");
}

fn any_manifest_change() -> impl Strategy<Value = (Value, Value)> {
    prop_oneof![
        (1_u32..5000).prop_map(|lines| (json!(["review", "max_diff_lines"]), json!(lines))),
        prop::collection::vec("[a-z*./#\"]{1,8}", 0..5)
            .prop_map(|globs| (json!(["review", "size_exclude"]), json!(globs))),
        "[a-z]{1,8}".prop_map(|branch| (json!(["default_branch"]), json!(branch))),
        any::<bool>().prop_map(|on| (json!(["spec", "enabled"]), json!(on))),
        Just((json!(["review", "max_diff_lines"]), Value::Null)),
        Just((json!(["review", "size_exclude"]), Value::Null)),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn a_save_and_its_undo_give_back_the_original_bytes(
        edits in prop::collection::vec(any_manifest_change(), 1..5),
        answer in "[a-zA-Z .:#]{1,60}",
        prompt in "[a-zA-Z .:#\\n]{0,60}",
        hours in prop::collection::vec(0_u8..24, 1..4),
        effort in prop::option::of("[a-z]{1,8}"),
    ) {
        // Setup
        let setup = Setup::new("undo");
        let mut changes: Vec<Change> =
            edits.into_iter().map(|(key, value)| set(&setup.manifest(), key, value)).collect();
        changes.push(set(&setup.rule(), json!(["criteria", "b"]), json!(format!("x{answer}"))));
        let archon = setup.root.join(".agents/archons/docs.toml");
        write(&archon, ARCHON);
        changes.push(text(&archon.with_extension("md"), Some(&prompt)));
        changes.push(set(&archon, json!(["schedule", "daily_hours"]), json!(hours)));
        changes.push(set(&archon, json!(["effort"]), json!(effort)));
        let plan = setup.plan(&changes);
        prop_assert_eq!(refusals(&plan), []);

        // Execute
        plan.write(&before(&plan)).expect("writes");
        let (changes, seen) = undo(&plan);
        setup.plan(&changes).write(&seen).expect("undoes");

        // Assert
        prop_assert_eq!(read(&setup.manifest()), MANIFEST);
        prop_assert_eq!(read(&setup.rule()), RULE);
        prop_assert_eq!(read(&archon), ARCHON);
        prop_assert!(!archon.with_extension("md").exists());
    }
}

#[test]
fn a_placeholder_is_added_changed_and_removed_and_the_rest_of_the_file_stays() {
    // Setup
    let setup = Setup::new("placeholders");
    let project = setup.root.join(".agents/templates/placeholders.ftl");
    let machine = setup.machine.config.with_file_name("templates").join("placeholders.ftl");
    write(&project, "# Who to ask\nteam = Platform\nsite = Here\n");
    let remove = Change::Value { path: project.clone(), key: vec![Step::Key("site".to_owned())], value: None };
    let changes =
        [set(&project, json!(["team"]), json!("Core {1}")), remove, set(&machine, json!(["desk"]), json!("Ours"))];

    // Execute
    let plan = setup.plan(&changes);
    plan.write(&before(&plan)).expect("write");
    let places = plan.places(&setup.machine, &[]).expect("places");

    // Assert
    assert_eq!(read(&project), "# Who to ask\nteam = Core { \"{\" }1{ \"}\" }\n");
    assert_eq!(read(&machine), "desk = Ours\n");
    assert_eq!(places[1].placeholders.texts, BTreeMap::from([("team".to_owned(), "Core {1}".to_owned())]));
}

#[test]
fn a_placeholder_with_a_name_of_egregores_is_refused_and_the_other_changes_go_on() {
    // Setup
    let setup = Setup::new("taken-placeholder");
    let project = setup.root.join(".agents/templates/placeholders.ftl");
    let changes = [set(&project, json!(["model"]), json!("opus")), set(&project, json!(["team"]), json!("Platform"))];

    // Execute
    let plan = setup.plan(&changes);

    // Assert
    assert_eq!(plan.refusals.iter().map(|refusal| refusal.change).collect::<Vec<_>>(), [Some(0)]);
    assert!(plan.refusals[0].reason.contains("fills in"), "{}", plan.refusals[0].reason);
    assert_eq!(plan.files[0].after.as_deref(), Some("team = Platform\n"));
}
