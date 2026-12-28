use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};

use super::{
    Applied, ApprovedChange, FileMode, Held, NewContent, apply_approved, open_component, open_dir, read_beneath,
};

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
    let after = NewContent { bytes: after.as_bytes(), mode: FileMode::Keep };
    ApprovedChange { path, before: before.map(str::as_bytes), after: Some(after) }
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o111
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
fn opening_a_component_refuses_a_symlink_and_closes_the_file_in_child_processes() {
    // Setup
    let dir = scratch("component");
    write(&dir.join("file"), "text\n");
    symlink(dir.join("file"), dir.join("link")).expect("symlink");
    let root = open_dir(&dir).expect("open the directory");

    // Execute
    let [file, link] = ["file", "link"].map(|name| open_component(&root, name, OFlags::RDONLY, Mode::empty()));

    // Assert
    let flags = rustix::io::fcntl_getfd(file.expect("the file opens")).expect("descriptor flags");
    assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
    assert!(link.is_err());
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_change_to_the_git_directory_is_refused_in_any_letter_case() {
    // Setup
    let dir = scratch("git-case");
    write(&dir.join("wt/.git/config"), "mine\n");

    // Execute
    let refused = [".git/config", ".GIT/config", ".Git/config"]
        .map(|path| apply_approved(&dir.join("wt"), &[change(path, Some("mine\n"), "evil\n")]).is_err());

    // Assert
    assert_eq!(refused, [true; 3]);
    assert_eq!(read(&dir.join("wt/.git/config")), "mine\n");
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

#[test]
fn an_overwrite_sets_the_executable_bit_in_the_same_file() {
    // Setup
    let dir = scratch("mode");
    let hook = dir.join("wt/.githooks/pre-commit");
    write(&hook, "old\n");
    let inode = fs::metadata(&hook).expect("metadata").ino();
    let after = |mode| Some(NewContent { bytes: b"new\n", mode });
    let executable =
        ApprovedChange { path: ".githooks/pre-commit", before: Some(b"old\n"), after: after(FileMode::Executable) };
    let regular = ApprovedChange { after: after(FileMode::Regular), ..executable };

    // Execute
    let first = apply_approved(&dir.join("wt"), &[executable]).expect("first");
    let executable_bits = mode_of(&hook);
    let second = apply_approved(&dir.join("wt"), &[regular]).expect("second");

    // Assert
    assert_eq!((first, second), (vec![Applied::Written], vec![Applied::Written]));
    assert_eq!((executable_bits, mode_of(&hook)), (0o111, 0));
    assert_eq!(fs::metadata(&hook).expect("metadata").ino(), inode);
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_deletion_removes_the_file_it_saw_and_leaves_its_directory() {
    // Setup
    let dir = scratch("delete");
    write(&dir.join("wt/.github/ci.yml"), "seen\n");
    write(&dir.join("wt/.github/kept.yml"), "edited meanwhile\n");
    let delete = |path| ApprovedChange { path, before: Some(b"seen\n"), after: None };

    // Execute
    let refused = apply_approved(&dir.join("wt"), &[delete(".github/ci.yml"), delete(".github/kept.yml")]);
    let survived = dir.join("wt/.github/ci.yml").exists();
    let removed = apply_approved(&dir.join("wt"), &[delete(".github/ci.yml")]).expect("removed");
    let again = apply_approved(&dir.join("wt"), &[delete(".github/ci.yml")]).expect("again");

    // Assert
    assert!(refused.is_err() && survived, "one failed check stops every deletion");
    assert_eq!((removed, again), (vec![Applied::Written], vec![Applied::AlreadyThere]));
    assert!(!dir.join("wt/.github/ci.yml").exists());
    assert!(dir.join("wt/.github").is_dir());
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_read_reports_files_and_refuses_to_follow_links() {
    // Setup
    let dir = scratch("read");
    write(&dir.join("home/secret"), "mine\n");
    write(&dir.join("wt/a/plain"), "text\n");
    symlink(dir.join("home"), dir.join("wt/linked")).expect("dir link");
    symlink(dir.join("home/secret"), dir.join("wt/link")).expect("file link");

    // Execute
    let held = ["a/plain", "a/missing", "missing/file", "a", "link", "linked/secret", "a/plain/below"]
        .map(|path| read_beneath(&dir.join("wt"), path).expect(path));

    // Assert
    let plain = Held::File { content: b"text\n".to_vec(), mode: FileMode::Regular };
    assert_eq!(held, [plain, Held::Absent, Held::Absent, Held::Other, Held::Other, Held::Other, Held::Other]);
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_file_too_large_for_the_daemon_to_hold_is_not_read() {
    // Setup
    let dir = scratch("large");
    fs::File::create(dir.join("wt/huge")).expect("create").set_len(1 << 40).expect("sparse");

    // Execute
    let held = read_beneath(&dir.join("wt"), "huge").expect("read");

    // Assert
    assert_eq!(held, Held::Other);
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_file_of_exactly_the_largest_size_is_still_read() {
    // Setup
    let dir = scratch("largest");
    let length = 16 * 1024 * 1024;
    fs::File::create(dir.join("wt/largest")).expect("create").set_len(length).expect("sparse");

    // Execute
    let held = read_beneath(&dir.join("wt"), "largest").expect("read");

    // Assert
    assert!(matches!(held, Held::File { content, .. } if u64::try_from(content.len()) == Ok(length)));
    drop(fs::remove_dir_all(&dir));
}
