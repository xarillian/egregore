//! Changes to archon files, their prompts, and the machine config that names them.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::tests::{Setup, before, read, refusals, set, text, undo, write};
use super::{Change, WriteTurn};

const ARCHON: &str = "# Tends the docs.\nharness = \"claude\" # cheap\nprompt_file = \"docs.md\"\n\n[schedule]\n# Early.\ndaily_hours = [9]\n";

fn machine_archon(setup: &Setup, name: &str) -> PathBuf {
    setup.machine.config.with_file_name("archons").join(name)
}

fn project_archon(setup: &Setup, name: &str) -> PathBuf {
    setup.root.join(".agents/archons").join(name)
}

fn slot(role: &str) -> Value {
    json!({"role": role, "harness": "claude", "model": "one", "daytime_slots": 1, "nighttime_slots": 1})
}

/// Returns the changes that add the archon `docs` with a prompt and an entry in `role_slots`.
fn added(setup: &Setup) -> Vec<Change> {
    vec![
        set(&setup.machine.config, json!(["role_slots", 2]), slot("docs")),
        text(&machine_archon(setup, "docs.toml"), Some(ARCHON)),
        text(&machine_archon(setup, "docs.md"), Some("Tend the docs.\n")),
    ]
}

#[test]
fn an_archon_file_and_its_prompt_and_its_role_slots_are_saved_in_one_plan() {
    // Setup
    let setup = Setup::new("archon-together");

    // Execute
    let plan = setup.plan(&added(&setup));
    plan.write(&before(&plan)).expect("writes");

    // Assert
    assert_eq!(refusals(&plan), []);
    assert_eq!(read(&machine_archon(&setup, "docs.toml")), ARCHON);
    assert_eq!(read(&machine_archon(&setup, "docs.md")), "Tend the docs.\n");
    assert!(read(&setup.machine.config).contains("role = \"docs\""));
}

#[test]
fn a_role_slot_for_an_archon_that_nothing_defines_is_refused() {
    // Setup
    let setup = Setup::new("archon-unknown");
    let changes = added(&setup);

    // Execute
    let plan = setup.plan(&changes[..1]);

    // Assert
    assert_eq!(plan.refusals.iter().map(|refusal| refusal.change).collect::<Vec<_>>(), [Some(0)]);
    assert!(plan.refusals[0].reason.contains("unknown role `docs`"), "{:?}", plan.refusals);
}

#[test]
fn a_new_archon_is_written_before_the_role_slot_that_names_it() {
    // Setup
    let setup = Setup::new("archon-order");
    let plan = setup.plan(&added(&setup));

    // Execute
    let mut files: Vec<_> = plan.files.iter().collect();
    files.sort_by_key(|file| WriteTurn::of(file));

    // Assert
    let order: Vec<_> = files.iter().map(|file| file.path.clone()).collect();
    let expected =
        [machine_archon(&setup, "docs.md"), machine_archon(&setup, "docs.toml"), setup.machine.config.clone()];
    assert_eq!(order, expected);
}

#[test]
fn a_removed_archon_loses_its_files_after_the_config_forgets_it() {
    // Setup
    let setup = Setup::new("archon-removed");
    let addition = setup.plan(&added(&setup));
    addition.write(&before(&addition)).expect("adds");
    let changes = [
        text(&machine_archon(&setup, "docs.toml"), None),
        text(&machine_archon(&setup, "docs.md"), None),
        set(&setup.machine.config, json!(["role_slots", 2]), Value::Null),
    ];

    // Execute
    let file_alone = setup.plan(&changes[..1]);
    let plan = setup.plan(&changes);
    let mut files: Vec<_> = plan.files.iter().collect();
    files.sort_by_key(|file| WriteTurn::of(file));
    plan.write(&before(&plan)).expect("removes");

    // Assert
    assert!(file_alone.refusals[0].reason.contains("unknown role `docs`"), "{:?}", file_alone.refusals);
    assert_eq!(refusals(&plan), []);
    assert_eq!(files[0].path, setup.machine.config);
    assert!(!machine_archon(&setup, "docs.toml").exists() && !machine_archon(&setup, "docs.md").exists());
}

#[test]
fn a_change_to_an_archon_keeps_every_comment_in_its_file() {
    // Setup
    let setup = Setup::new("archon-comments");
    let path = machine_archon(&setup, "docs.toml");
    write(&path, ARCHON);
    let changes = [
        set(&path, json!(["harness"]), json!("claude")),
        set(&path, json!(["schedule", "daily_hours"]), json!([1, 9])),
        set(&path, json!(["cpu_share"]), json!(0.5)),
    ];

    // Execute
    let plan = setup.plan(&changes);
    plan.write(&before(&plan)).expect("writes");

    // Assert
    let after = read(&path);
    assert_eq!(refusals(&plan), []);
    for kept in ["# Tends the docs.\n", "harness = \"claude\" # cheap\n", "# Early.\ndaily_hours = [1, 9]\n"] {
        assert!(after.contains(kept), "missing {kept:?} in {after}");
    }
}

#[test]
fn a_save_of_an_archon_and_its_undo_give_back_the_original_files() {
    // Setup
    let setup = Setup::new("archon-undo");
    let config = read(&setup.machine.config);
    let plan = setup.plan(&added(&setup));
    plan.write(&before(&plan)).expect("writes");

    // Execute
    let (changes, seen) = undo(&plan);
    setup.plan(&changes).write(&seen).expect("undoes");

    // Assert
    assert_eq!(read(&setup.machine.config), config);
    assert!(!machine_archon(&setup, "docs.toml").exists() && !machine_archon(&setup, "docs.md").exists());
}

#[test]
fn a_project_archon_that_asks_for_more_is_refused_until_the_same_save_approves_it() {
    // Setup
    let setup = Setup::new("archon-approval");
    let path = project_archon(&setup, "docs.toml");
    let ask = text(&path, Some("swarm_grants = [\"observe\"]\n"));
    let table = json!(["projects", "acme/app", "archons", "docs", "swarm_grants"]);
    let approve = set(&setup.machine.config, table.clone(), json!(["observe"]));

    // Execute
    let unapproved = setup.plan(std::slice::from_ref(&ask));
    let plan = setup.plan(&[ask, approve]);
    plan.write(&before(&plan)).expect("writes");
    let withdrawn = setup.plan(&[set(&setup.machine.config, table, Value::Null)]);

    // Assert
    assert_eq!(unapproved.refusals[0].path, path);
    assert!(unapproved.refusals[0].reason.contains("does not approve"), "{:?}", unapproved.refusals);
    assert_eq!(refusals(&plan), []);
    assert_eq!(withdrawn.refusals[0].path, path);
}

#[test]
fn a_drafted_prompt_that_leaves_the_archons_folder_is_refused() {
    // Setup
    let setup = Setup::new("archon-prompt");
    let outside = setup.root.with_file_name("outside");
    write(&outside.join("secret.md"), "secret");
    write(&project_archon(&setup, "other.toml"), "");
    symlink(&outside, setup.root.join(".agents/archons/link")).expect("link");
    symlink(outside.join("secret.md"), project_archon(&setup, "leaf.md")).expect("link");
    symlink(outside.join("new.md"), project_archon(&setup, "nowhere.md")).expect("link");
    let named = |prompt: &str| text(&project_archon(&setup, "docs.toml"), Some(&format!("prompt_file = {prompt:?}\n")));

    // Execute
    let refused = [
        vec![named("../../docs.md"), text(&setup.root.join("docs.md"), Some("Tend.\n"))],
        vec![named("link/secret.md")],
        vec![named("link/new.md"), text(&project_archon(&setup, "link/new.md"), Some("Tend.\n"))],
        vec![named("leaf.md"), text(&project_archon(&setup, "leaf.md"), Some("Tend.\n"))],
        vec![named("nowhere.md"), text(&project_archon(&setup, "nowhere.md"), Some("Tend.\n"))],
    ]
    .map(|changes| setup.plan(&changes));
    let accepted = setup.plan(&[named("docs.md"), text(&project_archon(&setup, "docs.md"), Some("Tend.\n"))]);

    // Assert
    for plan in refused {
        assert!(!plan.refusals.is_empty() && plan.files.is_empty(), "{:?}", plan.files);
    }
    assert_eq!(refusals(&accepted), []);
    assert_eq!(read(&outside.join("secret.md")), "secret");
}

#[test]
fn a_drafted_prompt_in_a_linked_archons_folder_is_refused() {
    // Setup
    let setup = Setup::new("archon-folder-link");
    let outside = setup.root.with_file_name("outside");
    fs::create_dir_all(&outside).expect("folder");
    symlink(&outside, setup.root.join(".agents/archons")).expect("link");
    let changes = [
        text(&project_archon(&setup, "docs.toml"), Some("prompt_file = \"docs.md\"\n")),
        text(&project_archon(&setup, "docs.md"), Some("Tend.\n")),
    ];

    // Execute
    let plan = setup.plan(&changes);

    // Assert
    assert_eq!((plan.refusals.len(), plan.files.len()), (2, 0), "{:?}", plan.refusals);
}

#[test]
fn a_file_that_only_a_draft_names_as_a_prompt_is_refused() {
    // Setup
    let setup = Setup::new("archon-named");
    let folder = setup.root.with_file_name("notes");
    let (named, drafted) = (folder.join("named.md"), folder.join("drafted.md"));
    write(&named, "Old.\n");
    write(&drafted, "Old.\n");
    let path = machine_archon(&setup, "docs.toml");
    write(&path, &format!("prompt_file = {named:?}\n"));
    let changes = [set(&path, json!(["prompt_file"]), json!(drafted)), text(&drafted, Some("New.\n"))];

    // Execute
    let of_draft = setup.plan(&changes);
    let of_disk = setup.plan(&[text(&named, Some("New.\n"))]);

    // Assert
    assert_eq!(of_draft.refusals.iter().map(|refusal| refusal.change).collect::<Vec<_>>(), [Some(1)]);
    assert!(of_draft.refusals[0].reason.contains("not part of the configuration"), "{:?}", of_draft.refusals);
    assert_eq!(refusals(&of_disk), []);
}

#[test]
fn an_archon_that_already_does_not_load_blocks_no_other_change() {
    // Setup
    let setup = Setup::new("archon-broken");
    let broken = machine_archon(&setup, "broken.toml");
    write(&broken, "effort = 3\n");
    write(&project_archon(&setup, "greedy.toml"), "swarm_grants = [\"observe\"]\n");
    let changes = [
        set(&setup.machine.config, json!(["role_slots", 2]), slot("broken")),
        text(&machine_archon(&setup, "docs.toml"), Some("")),
        text(&project_archon(&setup, "notes.toml"), Some("")),
        text(&project_archon(&setup, "greedy.md"), Some("Tend.\n")),
    ];

    // Execute
    let elsewhere = setup.plan(&changes);
    let of_the_broken = setup.plan(&[set(&broken, json!(["model"]), json!("one"))]);

    // Assert
    assert_eq!(refusals(&elsewhere), []);
    assert_eq!(of_the_broken.refusals[0].path, broken);
}

#[test]
fn an_archon_file_with_a_name_that_no_archon_can_have_is_refused() {
    // Setup
    let setup = Setup::new("archon-names");
    let long = format!("{}.toml", "a".repeat(33));

    for name in ["My Docs.toml", "aeon.toml", long.as_str(), ".docs.toml", "docs.sh"] {
        // Execute
        let plans = [machine_archon(&setup, name), project_archon(&setup, name)]
            .map(|path| setup.plan(&[text(&path, Some(""))]));

        // Assert
        assert!(plans.iter().all(|plan| plan.refusals.len() == 1 && plan.files.is_empty()), "{name}");
    }
}

#[test]
fn a_removed_archon_that_a_role_slot_still_names_is_the_file_that_is_refused() {
    // Setup
    let setup = Setup::new("archon-still-named");
    let plan = setup.plan(&added(&setup));
    plan.write(&before(&plan)).expect("writes");
    let path = machine_archon(&setup, "docs.toml");

    // Execute
    let plan = setup.plan(&[text(&path, None)]);

    // Assert
    assert_eq!(plan.refusals.iter().map(|refusal| &refusal.path).collect::<Vec<_>>(), [&path]);
}

#[test]
fn an_instruction_file_of_a_project_is_written_after_a_new_archon() {
    // Setup
    let setup = Setup::new("archon-and-document");
    let document = setup.root.join("AGENTS.md");
    let archon = project_archon(&setup, "docs.toml");
    let plan = setup.plan(&[text(&document, Some("Be brief.\n")), text(&archon, Some(""))]);

    // Execute
    let mut files: Vec<_> = plan.files.iter().collect();
    files.sort_by_key(|file| WriteTurn::of(file));

    // Assert
    assert_eq!(refusals(&plan), []);
    assert_eq!(files.iter().map(|file| &file.path).collect::<Vec<_>>(), [&archon, &document]);
}
