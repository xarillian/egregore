use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};

use super::{Applied, ApprovedChange, apply_approved};

fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("egregore-approved-{label}-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(dir.join("wt")).expect("worktree");
    dir
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(path, text).expect("write");
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("read")
}

fn change<'a>(path: &'a str, before: Option<&'a str>, after: &'a str) -> ApprovedChange<'a> {
    ApprovedChange { path, before, after }
}

#[test]
fn an_approved_change_lands_in_the_same_file_once() {
    // Setup
    let dir = scratch("in-place");
    let ci = dir.join("wt/.github/workflows/ci.yml");
    write(&ci, "on: push\n");
    let inode = fs::metadata(&ci).expect("metadata").ino();
    let changes = [change(".github/workflows/ci.yml", Some("on: push\n"), "on: [push, pull_request]\n")];

    // Execute
    let first = apply_approved(&dir.join("wt"), &changes).expect("first");
    let again = apply_approved(&dir.join("wt"), &changes).expect("again");

    // Assert
    assert_eq!((first, again), (vec![Applied::Written], vec![Applied::AlreadyThere]));
    assert_eq!(read(&ci), "on: [push, pull_request]\n");
    assert_eq!(fs::metadata(&ci).expect("metadata").ino(), inode, "the sandbox mounts the file by inode");
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_file_that_changed_since_the_request_stops_every_write() {
    // Setup
    let dir = scratch("moved-on");
    write(&dir.join("wt/Cargo.toml"), "a\n");
    write(&dir.join("wt/clippy.toml"), "edited meanwhile\n");
    let changes = [change("Cargo.toml", Some("a\n"), "b\n"), change("clippy.toml", Some("seen\n"), "approved\n")];

    // Execute
    let refused = apply_approved(&dir.join("wt"), &changes);

    // Assert
    assert!(refused.is_err_and(|err| err.to_string().contains("`clippy.toml` changed since the request")));
    assert_eq!(read(&dir.join("wt/Cargo.toml")), "a\n");
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_symlink_cannot_lead_the_write_out_of_the_worktree() {
    // Setup
    let dir = scratch("symlink");
    write(&dir.join("home/.github/ci.yml"), "mine\n");
    write(&dir.join("home/.bashrc"), "mine\n");
    symlink(dir.join("home/.github"), dir.join("wt/.github")).expect("dir link");
    symlink(dir.join("home/.bashrc"), dir.join("wt/rc")).expect("file link");

    // Execute
    let through_dir = apply_approved(&dir.join("wt"), &[change(".github/ci.yml", Some("mine\n"), "evil\n")]);
    let through_file = apply_approved(&dir.join("wt"), &[change("rc", Some("mine\n"), "evil\n")]);
    let into_git = apply_approved(&dir.join("wt"), &[change(".git/config", None, "evil\n")]);
    let upward = apply_approved(&dir.join("wt"), &[change("../home/.bashrc", Some("mine\n"), "evil\n")]);

    // Assert
    for refused in [through_dir, through_file, into_git, upward] {
        assert!(refused.is_err());
    }
    assert_eq!(
        (read(&dir.join("home/.github/ci.yml")), read(&dir.join("home/.bashrc"))),
        ("mine\n".into(), "mine\n".into())
    );
    assert!(!dir.join("wt/.git").exists());
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_new_file_is_created_with_the_directories_above_it() {
    // Setup
    let dir = scratch("new");
    let changes = [change(".agents/lints/no_sleep.toml", None, "deny = true\n")];

    // Execute
    let applied = apply_approved(&dir.join("wt"), &changes).expect("applied");

    // Assert
    assert_eq!(applied, [Applied::Written]);
    assert_eq!(read(&dir.join("wt/.agents/lints/no_sleep.toml")), "deny = true\n");
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_file_that_appears_between_the_check_and_the_write_is_reported_and_the_rest_stay_written() {
    // Setup
    let dir = scratch("raced");
    let changes = [change("new.txt", None, "first\n"), change("new.txt", None, "second\n")];

    // Execute
    let applied = apply_approved(&dir.join("wt"), &changes).expect("checked");

    // Assert
    assert_eq!(applied, [Applied::Written, Applied::Failed("`new.txt` changed since the request".to_owned())]);
    assert_eq!(read(&dir.join("wt/new.txt")), "first\n");
    drop(fs::remove_dir_all(&dir));
}
