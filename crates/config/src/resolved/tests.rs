use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{ResolvedConfig, main_checkout, repository_at};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("egregore-resolved-{name}-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).expect("scratch directory");
    fs::canonicalize(dir).expect("canonical scratch directory")
}

fn git(dir: &Path, args: &[&str]) {
    let ran = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(["-c", "protocol.file.allow=always", "-c", "core.hooksPath=/dev/null"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs");
    assert!(ran.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&ran.stderr));
}

fn repository(at: &Path) {
    fs::create_dir_all(at).expect("repository directory");
    git(at, &["init", "--quiet"]);
    git(at, &["commit", "--quiet", "--allow-empty", "-m", "first"]);
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("directory");
    fs::write(path, text).expect("write");
}

#[test]
fn a_worktree_outside_the_checkout_resolves_to_its_project() {
    // Setup
    let dir = scratch("worktree");
    let machine = dir.join("config.toml");
    repository(&dir.join("app"));
    write(&dir.join("app/.agents/egregore.toml"), "default_branch = \"trunk\"\n");
    write(&machine, &format!("[projects.\"acme/app\"]\npath = {:?}\n", dir.join("app")));
    git(&dir.join("app"), &["worktree", "add", "--quiet", "../elsewhere"]);
    fs::create_dir_all(dir.join("elsewhere/src")).expect("folder in the worktree");

    // Execute
    let resolved = ResolvedConfig::resolve(&dir.join("elsewhere/src"), &machine).expect("resolves");

    // Assert
    let project = resolved.project.expect("a project");
    assert_eq!(project.root, dir.join("app"));
    assert_eq!(project.entry.expect("listed").repo, "acme/app");
    assert_eq!(project.manifest.expect("manifest").config.default_branch, "trunk");
}

#[test]
fn a_folder_outside_every_project_has_the_machine_config_alone() {
    // Setup
    let dir = scratch("outside");
    let machine = dir.join("config.toml");
    write(&machine, "poll_interval_secs = 60\n");
    repository(&dir.join("unmanaged"));
    fs::create_dir_all(dir.join("plain")).expect("plain folder");

    // Execute
    let [plain, unmanaged, missing] = ["plain", "unmanaged", "missing"]
        .map(|folder| ResolvedConfig::resolve(&dir.join(folder), &machine).expect("resolves"));

    // Assert
    for resolved in [plain, unmanaged, missing] {
        assert_eq!(resolved.machine.expect("machine config").config.poll_interval_secs, 60);
        assert_eq!(resolved.project, None);
    }
}

#[test]
fn a_manifest_resolves_without_a_machine_config() {
    // Setup
    let dir = scratch("no-machine");
    repository(&dir.join("app"));
    write(&dir.join("app/.agents/egregore.toml"), "default_branch = \"trunk\"\n");

    // Execute
    let resolved = ResolvedConfig::resolve(&dir.join("app"), &dir.join("absent.toml")).expect("resolves");

    // Assert
    assert_eq!(resolved.machine, None);
    let project = resolved.project.expect("a project");
    assert_eq!(project.entry, None);
    assert_eq!(project.manifest.expect("manifest").path, dir.join("app/.agents/egregore.toml"));
}

#[test]
fn a_file_that_does_not_parse_is_an_error_and_not_an_absence() {
    // Setup
    let dir = scratch("broken");
    let (good, broken) = (dir.join("good.toml"), dir.join("broken.toml"));
    write(&good, "");
    write(&broken, "poll_interval_secs = 0\n");
    repository(&dir.join("app"));
    write(&dir.join("app/.agents/egregore.toml"), "default_branch = [\n");

    // Execute
    let machine = ResolvedConfig::resolve(&dir, &broken).expect_err("broken machine config").to_string();
    let manifest = ResolvedConfig::resolve(&dir.join("app"), &good).expect_err("broken manifest").to_string();

    // Assert
    assert!(machine.contains("poll_interval_secs"), "{machine}");
    assert!(manifest.contains("invalid egregore.toml"), "{manifest}");
}

#[test]
fn a_worktree_whose_git_directory_cannot_be_read_is_an_error_and_not_a_checkout() {
    // Setup
    let dir = scratch("unreadable");
    fs::create_dir_all(dir.join("git/commondir")).expect("a directory where git keeps a file");
    write(&dir.join("wt/.git"), "gitdir: ../git\n");

    // Execute
    let root = main_checkout(&dir.join("wt"));

    // Assert
    root.expect_err("commondir cannot be read");
}

#[test]
fn a_submodule_is_a_checkout_of_its_own() {
    // Setup
    let dir = scratch("submodule");
    repository(&dir.join("library"));
    repository(&dir.join("app"));
    git(&dir.join("app"), &["submodule", "--quiet", "add", "../library", "library"]);

    // Execute
    let root = main_checkout(&dir.join("app/library")).expect("resolves");

    // Assert
    assert_eq!(root, Some(dir.join("app/library")));
}

#[test]
fn a_worktree_of_a_bare_repository_is_its_own_main_checkout() {
    // Setup
    let dir = scratch("bare");
    repository(&dir.join("app"));
    git(&dir, &["clone", "--quiet", "--bare", "app", "app.git"]);
    git(&dir.join("app.git"), &["worktree", "add", "--quiet", "../wt"]);

    // Execute
    let root = main_checkout(&dir.join("wt")).expect("resolves");

    // Assert
    assert_eq!(root, Some(dir.join("wt")));
}

#[test]
fn a_folder_of_a_worktree_names_the_main_checkout_and_the_whole_path_of_its_remote() {
    // Setup
    let dir = scratch("repository");
    repository(&dir.join("app"));
    git(&dir.join("app"), &["remote", "add", "origin", "git@gitlab.com:group/sub/app.git"]);
    git(&dir.join("app"), &["worktree", "add", "--quiet", "../elsewhere"]);
    fs::create_dir_all(dir.join("elsewhere/src")).expect("folder in the worktree");

    // Execute
    let (root, repo) = repository_at(&dir.join("elsewhere/src")).expect("a repository");

    // Assert
    assert_eq!((root, repo.to_string()), (dir.join("app"), "group/sub/app".to_owned()));
}

#[test]
fn a_folder_without_a_repository_or_a_remote_names_no_project() {
    // Setup
    let dir = scratch("no-repository");
    repository(&dir.join("app"));
    fs::create_dir_all(dir.join("plain")).expect("plain folder");

    // Execute
    let reasons = ["plain", "app"].map(|folder| repository_at(&dir.join(folder)).expect_err("no project").to_string());

    // Assert
    assert!(reasons[0].contains("is not in a git repository"), "{}", reasons[0]);
    assert!(reasons[1].contains("has no remote named origin"), "{}", reasons[1]);
}
