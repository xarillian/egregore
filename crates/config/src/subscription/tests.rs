use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use super::{Current, CurrentPlaces, Subscription, subscribe, subscribe_to_places};
use crate::places::MachineFiles;

/// Longer than any file event takes to arrive, so a test that waits this long has failed.
const PATIENCE: Duration = Duration::from_secs(20);
/// Long enough for a call that should not come.
const QUIET: Duration = Duration::from_millis(700);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("egregore-subscription-{name}-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).expect("scratch directory");
    fs::canonicalize(dir).expect("canonical scratch directory")
}

fn subscribed(folder: &Path, machine: &Path) -> (Subscription, Receiver<Current>) {
    let (sender, calls) = channel();
    let subscription = subscribe(folder, machine, move |current| drop(sender.send(current))).expect("subscribes");
    (subscription, calls)
}

fn next(calls: &Receiver<Current>) -> Current {
    calls.recv_timeout(PATIENCE).unwrap_or_else(|err| Err(format!("no call: {err}")))
}

fn poll_interval(current: Current) -> Option<u64> {
    current.expect("loads").machine.map(|machine| machine.config.poll_interval_secs)
}

#[test]
fn an_edit_that_replaces_the_file_reaches_the_subscriber_and_a_comment_does_not() {
    // Setup
    let dir = scratch("replaced");
    let machine = dir.join("config.toml");
    fs::write(&machine, "poll_interval_secs = 60\n").expect("config");
    let (_subscription, calls) = subscribed(&dir, &machine);
    let first = poll_interval(next(&calls));

    // Execute
    fs::write(&machine, "# a note\npoll_interval_secs = 60\n").expect("comment");
    let after_comment = calls.recv_timeout(QUIET);
    fs::write(dir.join("new.toml"), "poll_interval_secs = 90\n").expect("new config");
    fs::rename(dir.join("new.toml"), &machine).expect("replace");
    let after_edit = poll_interval(next(&calls));

    // Assert
    assert_eq!(first, Some(60));
    assert!(after_comment.is_err(), "{after_comment:?}");
    assert_eq!(after_edit, Some(90));
}

#[test]
fn an_edit_to_the_file_a_symlink_names_reaches_the_subscriber() {
    // Setup
    let dir = scratch("symlink");
    let (machine, target) = (dir.join("config/config.toml"), dir.join("dotfiles/config.toml"));
    for file in [&machine, &target] {
        fs::create_dir_all(file.parent().expect("parent")).expect("directory");
    }
    fs::write(&target, "poll_interval_secs = 60\n").expect("target");
    std::os::unix::fs::symlink(&target, &machine).expect("symlink");
    let (_subscription, calls) = subscribed(&dir, &machine);
    let first = poll_interval(next(&calls));

    // Execute
    fs::write(&target, "poll_interval_secs = 90\n").expect("edit");

    // Assert
    assert_eq!([first, poll_interval(next(&calls))], [Some(60), Some(90)]);
}

#[test]
fn a_config_and_a_manifest_in_directories_that_did_not_exist_reach_the_subscriber() {
    // Setup
    let dir = scratch("created");
    let machine = dir.join("home/egregore/config.toml");
    fs::create_dir_all(dir.join("app/.git")).expect("checkout");
    let (_subscription, calls) = subscribed(&dir.join("app"), &machine);
    let first = next(&calls).expect("loads");

    // Execute
    fs::create_dir_all(dir.join("app/.agents")).expect("manifest directory");
    fs::write(dir.join("app/.agents/egregore.toml"), "default_branch = \"trunk\"\n").expect("manifest");
    let with_manifest = next(&calls).expect("loads");
    fs::create_dir_all(dir.join("home/egregore")).expect("config directory");
    fs::write(&machine, "poll_interval_secs = 90\n").expect("config");
    let with_both = next(&calls);

    // Assert
    assert_eq!((first.machine, first.project), (None, None));
    let manifest = with_manifest.project.and_then(|project| project.manifest).expect("manifest");
    assert_eq!(manifest.config.default_branch, "trunk");
    assert_eq!(poll_interval(with_both), Some(90));
}

#[test]
fn a_broken_file_reaches_the_subscriber_as_its_reason() {
    // Setup
    let dir = scratch("broken");
    let machine = dir.join("config.toml");
    fs::write(&machine, "poll_interval_secs = 60\n").expect("config");
    let (_subscription, calls) = subscribed(&dir, &machine);
    drop(next(&calls));

    // Execute
    fs::write(&machine, "poll_interval_secs = 0\n").expect("broken config");

    // Assert
    let reason = next(&calls).expect_err("does not load");
    assert!(reason.contains("poll_interval_secs must be greater than zero"), "{reason}");
}

#[test]
fn a_dropped_subscription_makes_no_more_calls() {
    // Setup
    let dir = scratch("dropped");
    let machine = dir.join("config.toml");
    let (subscription, calls) = subscribed(&dir, &machine);
    drop(next(&calls));

    // Execute
    drop(subscription);
    fs::write(&machine, "poll_interval_secs = 90\n").expect("config");

    // Assert
    assert!(calls.recv_timeout(PATIENCE).is_err());
}

#[test]
fn a_new_rule_of_a_listed_project_reaches_the_subscriber_of_every_place() {
    // Setup
    let dir = scratch("places");
    let machine = MachineFiles { config: dir.join("config.toml"), home: dir.join("home") };
    let root = dir.join("app");
    fs::create_dir_all(root.join(".agents")).expect("checkout");
    fs::write(&machine.config, format!("[projects.\"acme/app\"]\npath = {root:?}\n")).expect("config");
    let (sender, calls) = channel();
    let _subscription =
        subscribe_to_places(machine, move |current: CurrentPlaces| drop(sender.send(current))).expect("subscribes");
    let rules = |places: CurrentPlaces| places.expect("places")[1].rules.len();
    let before = rules(calls.recv_timeout(PATIENCE).expect("first call"));

    // Execute
    let lints = root.join(".agents/lints");
    fs::create_dir_all(&lints).expect("lints");
    fs::write(lints.join("names.yml"), "instructions: Is it?\ncriteria:\n  a: One.\nmerges_on: [a]\n").expect("lint");

    // Assert
    assert_eq!(before, 0);
    assert_eq!(rules(calls.recv_timeout(PATIENCE).expect("second call")), 1);
}

#[test]
fn an_added_issue_template_reaches_the_subscriber() {
    // Setup
    let dir = scratch("issue-template");
    let root = dir.join("app");
    fs::create_dir_all(&root).expect("checkout");
    let config = dir.join("config.toml");
    fs::write(&config, format!("[projects.\"acme/app\"]\npath = {root:?}\n")).expect("config");
    let (sender, calls) = channel();
    let machine = MachineFiles { config, home: dir.join("home") };
    let _subscription =
        subscribe_to_places(machine, move |current: CurrentPlaces| drop(sender.send(current))).expect("subscribes");
    let templates = |places: CurrentPlaces| {
        places.expect("places").remove(1).issue_templates.expect("a project has issue templates").files.len()
    };
    let before = templates(calls.recv_timeout(PATIENCE).expect("first call"));

    // Execute
    let folder = root.join(".github/ISSUE_TEMPLATE");
    fs::create_dir_all(&folder).expect("folder");
    fs::write(folder.join("bug.md"), "# Steps\n").expect("template");

    // Assert
    assert_eq!(before, 0);
    assert_eq!(templates(calls.recv_timeout(PATIENCE).expect("second call")), 1);
}

#[test]
fn an_added_archon_file_reaches_the_subscriber() {
    for folder_exists in [true, false] {
        // Setup
        let dir = scratch(&format!("archon-{folder_exists}"));
        let machine = dir.join("config.toml");
        fs::write(&machine, "poll_interval_secs = 60\n").expect("config");
        if folder_exists {
            fs::create_dir(dir.join("archons")).expect("folder");
        }
        let (_subscription, calls) = subscribed(&dir, &machine);
        drop(next(&calls));

        // Execute
        fs::create_dir_all(dir.join("archons")).expect("folder");
        fs::write(dir.join("archons/docs.toml"), "effort = \"high\"\n").expect("archon file");

        // Assert
        let archons = next(&calls).expect("loads").machine.expect("machine config").config.archons;
        assert_eq!(archons.iter().map(|archon| archon.name.as_str()).collect::<Vec<_>>(), ["docs"]);
    }
}

#[cfg(unix)]
#[test]
fn a_prompt_in_a_folder_that_cannot_be_read_does_not_keep_the_places_from_the_subscriber() {
    use std::os::unix::fs::PermissionsExt as _;

    // Setup
    let dir = scratch("unreadable-prompt");
    let machine = MachineFiles { config: dir.join("config.toml"), home: dir.join("home") };
    let closed = dir.join("closed");
    fs::create_dir_all(dir.join("archons")).expect("folder");
    fs::create_dir(&closed).expect("closed folder");
    fs::write(&machine.config, "").expect("config");
    fs::write(dir.join("archons/docs.toml"), format!("prompt_file = {:?}\n", closed.join("docs.md"))).expect("archon");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).expect("close");
    let (sender, calls) = channel();

    // Execute
    let subscription = subscribe_to_places(machine, move |current: CurrentPlaces| drop(sender.send(current)));
    let first = calls.recv_timeout(PATIENCE).expect("first call");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).expect("open");

    // Assert
    drop(subscription.expect("subscribes"));
    assert_eq!(first.expect("places")[0].archons.len(), 1);
}
