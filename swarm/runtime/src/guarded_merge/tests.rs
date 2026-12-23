use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use egregore_contracts::GuardedFiles;
use egregore_contracts::error::Result;
use egregore_test_support::write_executable;

use super::{
    Class, Entry, Found, MergeOutcome, Patterns, Sides, Version, bring_guarded_files, classify, merge_default,
    written_version,
};
use crate::git::{run_git, run_git_with_input};

const GUARDED: &str = "config.toml\nhook.sh\nci/\nnew.toml\n";

/// An origin, its main checkout on `main`, and a worktree on `egregore/issue-1` with one commit of its own.
struct Repo {
    dir: PathBuf,
    checkout: PathBuf,
    worktree: PathBuf,
}

impl Repo {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("egregore-guarded-{label}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        let checkout = dir.join("repo");
        fs::create_dir_all(&checkout).expect("checkout");
        git(&dir, &["init", "--quiet", "--bare", "--initial-branch=main", "origin.git"]);
        git(&checkout, &["init", "--quiet", "--initial-branch=main"]);
        for (key, value) in [("user.name", "test"), ("user.email", "test@localhost"), ("commit.gpgsign", "false")] {
            git(&checkout, &["config", key, value]);
        }
        git(&checkout, &["remote", "add", "origin", &dir.join("origin.git").display().to_string()]);
        let worktree = checkout.join(".agents/worktrees/issue-1");
        let repo = Self { dir, checkout, worktree };
        repo.advance(&[
            (".agents/guardrails", Some(GUARDED)),
            ("config.toml", Some("one\n")),
            ("hook.sh", Some("true\n")),
            ("ci/changed.yml", Some("one\n")),
            ("ci/removed.yml", Some("one\n")),
            ("plain.txt", Some("one\n")),
        ]);
        let path = repo.worktree.display().to_string();
        git(&repo.checkout, &["worktree", "add", "--quiet", "-b", "egregore/issue-1", &path]);
        repo.commit_on_branch("branch.txt", "mine\n");
        repo
    }

    /// Commits `changes` to the default branch, pushes it, and returns the new tip.
    fn advance(&self, changes: &[(&str, Option<&str>)]) -> String {
        apply(&self.checkout, changes);
        git(&self.checkout, &["add", "--all", "--", ".", ":!.agents/worktrees"]);
        git(&self.checkout, &["commit", "--quiet", "-m", "advance"]);
        git(&self.checkout, &["push", "--quiet", "origin", "main"]);
        git(&self.checkout, &["rev-parse", "HEAD"])
    }

    fn commit_on_branch(&self, path: &str, content: &str) {
        apply(&self.worktree, &[(path, Some(content))]);
        git(&self.worktree, &["add", "--all"]);
        git(&self.worktree, &["commit", "--quiet", "-m", "mine"]);
    }

    fn bring(&self, tip: &str) -> Result<GuardedFiles> {
        bring_guarded_files(&self.dir.join("state"), &self.worktree, "main", tip)
    }

    fn merge(&self, tip: &str) -> Result<MergeOutcome> {
        merge_default(&self.worktree, "main", tip)
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.worktree.join(path)).ok()
    }

    fn status(&self) -> String {
        git(&self.worktree, &["status", "--porcelain", "--untracked-files=all"])
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.dir));
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    run_git(dir, args).expect("git").trim_end().to_owned()
}

fn apply(dir: &Path, changes: &[(&str, Option<&str>)]) {
    for (path, content) in changes {
        let path = dir.join(path);
        match content {
            Some(content) => {
                fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
                fs::write(path, content).expect("write");
            }
            None => fs::remove_file(path).expect("remove"),
        }
    }
}

fn brought(paths: &[&str]) -> GuardedFiles {
    GuardedFiles::Brought(paths.iter().map(|path| (*path).to_owned()).collect())
}

fn file(oid: &str) -> Version {
    Some(Entry { mode: "100644".to_owned(), oid: oid.to_owned() })
}

#[test]
fn each_combination_of_sides_and_worktree_gets_its_class() {
    // Setup
    let (old, new, mine, older) = (file("old"), file("new"), file("mine"), file("older"));
    let link = Some(Entry { mode: "120000".to_owned(), oid: "link".to_owned() });
    let holds = |version: &Version| Found::Version(version.clone());
    let bring = |version: &Version| Some(Class::Bring(version.clone()));
    let table = [
        // base, head, tip, worktree, expected
        (&old, &old, &old, holds(&old), None),
        (&old, &old, &old, holds(&mine), None),
        (&old, &old, &old, holds(&older), bring(&old)),
        (&old, &new, &new, holds(&new), None),
        (&old, &old, &new, holds(&new), Some(Class::Brought)),
        (&old, &old, &new, holds(&old), bring(&new)),
        (&old, &old, &new, holds(&older), bring(&new)),
        (&None, &None, &new, holds(&None), bring(&new)),
        (&old, &old, &None, holds(&old), bring(&None)),
        (&old, &old, &None, holds(&None), Some(Class::Brought)),
        (&old, &old, &new, holds(&mine), Some(Class::Contested)),
        (&old, &old, &new, Found::Other, Some(Class::Contested)),
        (&old, &mine, &old, holds(&mine), None),
        (&old, &mine, &new, holds(&mine), Some(Class::Contested)),
        (&None, &mine, &new, holds(&mine), Some(Class::Contested)),
        (&old, &old, &link, holds(&old), Some(Class::Contested)),
        (&link, &link, &link, Found::Other, None),
    ];

    for (row, (base, head, tip, found, expected)) in table.into_iter().enumerate() {
        // Execute
        let sides = Sides { base: base.clone(), head: head.clone(), tip: tip.clone() };
        let class = classify(&sides, &found, || Ok(vec![older.clone()])).expect("class");

        // Assert
        assert_eq!(class, expected, "row {row}");
    }
}

#[test]
fn a_log_line_yields_the_version_it_wrote() {
    // Setup
    let lines = [":000000 100644 0000 aaaa A\tpath", ":100644 000000 aaaa 0000 D\tpath", "noise"];

    // Execute
    let versions = lines.map(written_version);

    // Assert
    assert_eq!(versions, [Some(file("aaaa")), Some(None), None]);
}

#[test]
fn a_pattern_guards_what_it_covers_and_what_is_below_it() {
    // Setup
    let patterns = Patterns::parse(b"# comment\nsettings\n**/AGENTS.md\n");

    // Execute
    let guarded =
        ["settings", "settings/a.toml", "crates/a/AGENTS.md", "other"].map(|path| patterns.guard(Path::new(path)));

    // Assert
    assert_eq!(guarded, [true, true, true, false]);
}

#[test]
fn guarded_files_the_branch_left_alone_are_brought_and_the_merge_leaves_them_in_place() {
    // Setup
    let repo = Repo::new("merge");
    let tip = repo.advance(&[
        ("config.toml", Some("two\n")),
        ("ci/changed.yml", Some("two\n")),
        ("ci/added.yml", Some("two\n")),
        ("ci/removed.yml", None),
        ("new.toml", Some("two\n")),
        ("plain.txt", Some("two\n")),
    ]);
    fs::set_permissions(repo.checkout.join("hook.sh"), fs::Permissions::from_mode(0o755)).expect("chmod");
    let tip_with_mode = repo.advance(&[("hook.sh", Some("true\n"))]);

    // Execute
    let written = repo.bring(&tip_with_mode).expect("bring");
    let again = repo.bring(&tip_with_mode).expect("bring again");
    let outcome = repo.merge(&tip_with_mode).expect("merge");

    // Assert
    let paths = ["ci/added.yml", "ci/changed.yml", "ci/removed.yml", "config.toml", "hook.sh", "new.toml"];
    assert_eq!((written, again), (brought(&paths), brought(&[])), "{tip}");
    assert_eq!(outcome, MergeOutcome::Merged);
    assert_eq!(repo.status(), "");
    assert_eq!(repo.read("ci/removed.yml"), None);
    assert_eq!(repo.read("new.toml").as_deref(), Some("two\n"));
    assert_eq!(repo.read("plain.txt").as_deref(), Some("two\n"));
    assert_ne!(fs::metadata(repo.worktree.join("hook.sh")).expect("hook").permissions().mode() & 0o111, 0);
    assert_eq!(git(&repo.worktree, &["diff", "--name-only", &tip_with_mode, "HEAD"]), "branch.txt");
    assert_eq!(repo.merge(&tip_with_mode).expect("merged"), MergeOutcome::AlreadyContained);
    assert_eq!(repo.bring(&tip_with_mode).expect("nothing"), brought(&[]));
}

#[test]
fn a_newer_tip_replaces_what_an_uncommitted_hand_over_brought() {
    // Setup
    let repo = Repo::new("newer");
    let first = repo.advance(&[("config.toml", Some("two\n")), ("ci/changed.yml", Some("two\n"))]);
    repo.bring(&first).expect("first");
    let second = repo.advance(&[("config.toml", Some("three\n")), ("ci/changed.yml", Some("one\n"))]);

    // Execute
    let written = repo.bring(&second).expect("second");

    // Assert
    assert_eq!(written, brought(&["ci/changed.yml", "config.toml"]));
    assert_eq!(repo.read("config.toml").as_deref(), Some("three\n"));
    assert_eq!(repo.read("ci/changed.yml").as_deref(), Some("one\n"), "the default branch went back to it");
    assert_eq!(repo.merge(&second).expect("merge"), MergeOutcome::Merged);
    assert_eq!(repo.status(), "");
}

#[test]
fn the_content_written_is_the_named_commits_whatever_the_default_branch_ref_says() {
    // Setup
    let repo = Repo::new("ref");
    let tip = repo.advance(&[("config.toml", Some("two\n"))]);
    repo.advance(&[("config.toml", Some("moved\n"))]);

    // Execute
    repo.bring(&tip).expect("bring");

    // Assert
    assert_eq!(repo.read("config.toml").as_deref(), Some("two\n"));
}

#[test]
fn a_planted_object_in_the_shared_store_stops_every_write() {
    // Setup
    let repo = Repo::new("planted");
    let tip = repo.advance(&[("ci/changed.yml", Some("two\n")), ("config.toml", Some("two\n"))]);
    let object = |oid: &str| {
        let (directory, file) = oid.split_at_checked(2).expect("an object id");
        repo.checkout.join(".git/objects").join(directory).join(file)
    };
    let wanted = object(&git(&repo.checkout, &["rev-parse", &format!("{tip}:config.toml")]));
    let planted = run_git_with_input(&repo.checkout, &["hash-object", "-w", "--stdin"], b"evil\n").expect("plant");
    fs::remove_file(&wanted).expect("unlink");
    fs::copy(object(planted.trim()), &wanted).expect("overwrite");

    // Execute
    let refused = repo.bring(&tip);

    // Assert
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(repo.read("config.toml").as_deref(), Some("one\n"));
    assert_eq!(repo.read("ci/changed.yml").as_deref(), Some("one\n"));
    assert!(fs::read_dir(repo.dir.join("state/merge-tips")).expect("copies").next().is_none());
}

#[test]
fn nothing_is_brought_while_a_merge_is_under_way() {
    // Setup
    let repo = Repo::new("under-way");
    repo.commit_on_branch("plain.txt", "mine\n");
    let conflicting = repo.advance(&[("plain.txt", Some("theirs\n"))]);
    repo.merge(&conflicting).expect("stops");
    let tip = repo.advance(&[("config.toml", Some("two\n"))]);

    // Execute
    let written = repo.bring(&tip).expect("bring");
    let second_merge = repo.merge(&tip);

    // Assert
    assert_eq!(written, brought(&[]));
    assert_eq!(repo.read("config.toml").as_deref(), Some("one\n"));
    assert!(second_merge.is_err_and(|err| err.to_string().contains("already under way")));
}

#[test]
fn a_file_both_sides_changed_waits_for_an_approved_content() {
    // Setup
    let repo = Repo::new("contested");
    repo.commit_on_branch("config.toml", "mine\n");
    repo.commit_on_branch("new.toml", "mine\n");
    let tip = repo.advance(&[("config.toml", Some("theirs\n")), ("new.toml", Some("theirs\n"))]);

    // Execute
    let written = repo.bring(&tip).expect("bring");
    let outcome = repo.merge(&tip).expect("merge");
    let left = (repo.read("config.toml"), repo.read("new.toml"));
    let early_commit = run_git(&repo.worktree, &["commit", "--quiet", "--no-edit"]);
    apply(&repo.worktree, &[("config.toml", Some("both\n")), ("new.toml", Some("both\n"))]);
    git(&repo.worktree, &["add", "config.toml", "new.toml"]);
    git(&repo.worktree, &["commit", "--quiet", "--no-edit"]);

    // Assert
    assert_eq!(written, brought(&[]));
    let both = vec!["config.toml".to_owned(), "new.toml".to_owned()];
    let MergeOutcome::Stopped { unmerged, contested, .. } = outcome else { panic!("not stopped: {outcome:?}") };
    assert_eq!((unmerged, contested), (both.clone(), both));
    assert_eq!(left, (Some("mine\n".to_owned()), Some("mine\n".to_owned())));
    assert!(early_commit.is_err());
    assert_eq!(repo.status(), "");
}

#[test]
fn a_stopped_merge_aborts_without_leaving_files() {
    // Setup
    let repo = Repo::new("abort");
    repo.commit_on_branch("config.toml", "mine\n");
    let tip = repo.advance(&[("config.toml", Some("theirs\n")), ("added.txt", Some("theirs\n"))]);
    repo.bring(&tip).expect("bring");
    repo.merge(&tip).expect("stops");

    // Execute
    git(&repo.worktree, &["add", "config.toml"]);
    git(&repo.worktree, &["merge", "--abort"]);

    // Assert
    assert_eq!(repo.status(), "");
    assert_eq!(repo.read("added.txt"), None);
}

#[test]
fn a_merge_refuses_a_guarded_file_that_was_not_brought() {
    // Setup
    let repo = Repo::new("not-brought");
    let tip = repo.advance(&[("config.toml", Some("two\n"))]);

    // Execute
    let refused = repo.merge(&tip);

    // Assert
    assert!(refused.is_err_and(|err| err.to_string().contains("has not brought")));
    assert_eq!(repo.status(), "");
}

#[test]
fn a_merge_refuses_uncommitted_work() {
    // Setup
    let repo = Repo::new("dirty");
    let tip = repo.advance(&[("config.toml", Some("two\n"))]);
    repo.bring(&tip).expect("bring");
    apply(&repo.worktree, &[("plain.txt", Some("half done\n"))]);

    // Execute
    let refused = repo.merge(&tip);

    // Assert
    assert!(refused.is_err_and(|err| err.to_string().ends_with("Uncommitted changes: plain.txt")));
    assert_eq!(git(&repo.worktree, &["log", "-1", "--format=%s"]), "mine");
}

#[test]
fn a_merge_that_would_replace_a_guarded_file_does_not_start() {
    // Setup
    let repo = Repo::new("replace");
    git(&repo.worktree, &["rm", "--quiet", "config.toml"]);
    git(&repo.worktree, &["commit", "--quiet", "-m", "delete"]);
    let tip = repo.advance(&[("config.toml", Some("two\n")), ("added.txt", Some("theirs\n"))]);

    // Execute
    let refused = repo.merge(&tip);

    // Assert
    assert!(refused.is_err_and(|err| err.to_string().contains("would have to replace")));
    assert_eq!(repo.status(), "");
    assert_eq!(repo.read("added.txt"), None);
}

#[test]
fn a_merge_that_fails_partway_removes_only_what_it_created() {
    // Setup
    let repo = Repo::new("partway");
    repo.advance(&[("locked/file.txt", Some("one\n"))]);
    git(&repo.worktree, &["merge", "--quiet", "--no-edit", "main"]);
    let tip = repo.advance(&[("a-added.txt", Some("theirs\n")), ("locked/file.txt", Some("two\n"))]);
    apply(&repo.worktree, &[("scratch.txt", Some("kept\n"))]);
    let locked = repo.worktree.join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).expect("lock");

    // Execute
    let failed = repo.merge(&tip);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock");

    // Assert
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(repo.status(), "?? scratch.txt");
}

#[test]
fn files_taken_by_an_aborted_merge_are_still_the_default_branchs() {
    // Setup
    let repo = Repo::new("aborted-take");
    repo.commit_on_branch("plain.txt", "mine\n");
    let first = repo.advance(&[("config.toml", Some("two\n")), ("plain.txt", Some("theirs\n"))]);
    repo.bring(&first).expect("first");
    repo.merge(&first).expect("stops on plain.txt");
    git(&repo.worktree, &["merge", "--abort"]);
    let second = repo.advance(&[("config.toml", Some("three\n")), ("plain.txt", Some("one\n"))]);

    // Execute
    let written = repo.bring(&second).expect("second");
    let outcome = repo.merge(&second).expect("merge");

    // Assert
    assert_eq!(written, brought(&["config.toml"]));
    assert_eq!(outcome, MergeOutcome::Merged);
    assert_eq!(repo.read("config.toml").as_deref(), Some("three\n"));
    assert_eq!(repo.status(), "");
}

#[test]
fn a_file_the_default_branch_added_and_removed_again_leaves_the_branch() {
    // Setup
    let repo = Repo::new("added-removed");
    repo.commit_on_branch("plain.txt", "mine\n");
    let added = repo.advance(&[("ci/taken.yml", Some("new\n")), ("plain.txt", Some("theirs\n"))]);
    repo.bring(&added).expect("added");
    repo.merge(&added).expect("stops on plain.txt");
    git(&repo.worktree, &["merge", "--abort"]);
    repo.advance(&[("ci/held.yml", Some("new\n")), ("plain.txt", Some("one\n"))]);
    let held = git(&repo.checkout, &["rev-parse", "HEAD"]);
    repo.bring(&held).expect("held");
    let tip = repo.advance(&[("ci/held.yml", None), ("ci/taken.yml", None)]);

    // Execute
    let written = repo.bring(&tip).expect("removed");
    let outcome = repo.merge(&tip).expect("merge");

    // Assert
    assert_eq!(written, brought(&["ci/held.yml", "ci/taken.yml"]));
    assert_eq!(outcome, MergeOutcome::Merged);
    assert_eq!(repo.status(), "");
    assert_eq!(git(&repo.worktree, &["diff", "--name-only", &tip, "HEAD"]), "branch.txt\nplain.txt");
}

#[test]
fn a_guarded_file_git_converts_on_checkout_is_still_recognised() {
    // Setup
    let repo = Repo::new("crlf");
    let attributed = repo.advance(&[(".gitattributes", Some("*.yml text eol=crlf\n"))]);
    git(&repo.worktree, &["merge", "--quiet", "--no-edit", &attributed]);
    fs::remove_file(repo.worktree.join("ci/changed.yml")).expect("remove");
    git(&repo.worktree, &["checkout", "--", "ci/changed.yml"]);
    let tip = repo.advance(&[("ci/changed.yml", Some("two\n"))]);

    // Execute
    let before = repo.read("ci/changed.yml");
    let written = repo.bring(&tip).expect("bring");
    let outcome = repo.merge(&tip).expect("merge");

    // Assert
    assert_eq!(before.as_deref(), Some("one\r\n"));
    assert_eq!(written, brought(&["ci/changed.yml"]));
    assert_eq!(outcome, MergeOutcome::Merged);
    assert_eq!(repo.status(), "");
}

#[test]
fn a_merge_fetches_a_commit_the_repository_does_not_hold() {
    // Setup
    let repo = Repo::new("fetch");
    let elsewhere = repo.dir.join("elsewhere");
    git(&repo.dir, &["clone", "--quiet", "origin.git", "elsewhere"]);
    apply(&elsewhere, &[("plain.txt", Some("two\n"))]);
    let identity = ["-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false"];
    git(&elsewhere, &[identity.as_slice(), &["commit", "--quiet", "--all", "-m", "advance"]].concat());
    git(&elsewhere, &["push", "--quiet", "origin", "main"]);
    let tip = git(&elsewhere, &["rev-parse", "HEAD"]);

    // Execute
    let outcome = repo.merge(&tip);
    let unknown = repo.merge("0123456789012345678901234567890123456789");

    // Assert
    assert_eq!(outcome.expect("merge"), MergeOutcome::Merged);
    assert!(unknown.is_err_and(|err| err.to_string().contains("even after fetching main")));
}

#[test]
fn a_hook_that_refuses_the_merge_commit_is_reported() {
    // Setup
    let repo = Repo::new("hook");
    let tip = repo.advance(&[("plain.txt", Some("two\n"))]);
    let hooks = repo.dir.join("hooks");
    write_executable(&hooks.join("pre-merge-commit"), "#!/bin/sh\necho not today >&2\nexit 1\n").expect("hook");
    git(&repo.checkout, &["config", "core.hooksPath", &hooks.display().to_string()]);

    // Execute
    let outcome = repo.merge(&tip).expect("stops");

    // Assert
    let MergeOutcome::Stopped { unmerged, report, .. } = outcome else { panic!("not stopped: {outcome:?}") };
    assert_eq!(unmerged, Vec::<String>::new());
    assert!(report.contains("not today"), "{report}");
}

#[test]
fn a_branch_change_under_the_take_subject_still_needs_an_approval() {
    // Setup
    let repo = Repo::new("forged-take");
    apply(&repo.worktree, &[("config.toml", Some("mine\n"))]);
    let subject = "chore: take guarded files from main at 0000000";
    git(&repo.worktree, &["commit", "--quiet", "--all", "-m", subject]);
    let tip = repo.advance(&[("config.toml", Some("two\n"))]);

    // Execute
    let written = repo.bring(&tip).expect("bring");

    // Assert
    assert_eq!(written, brought(&[]));
    assert_eq!(repo.read("config.toml").as_deref(), Some("mine\n"));
}

#[test]
fn a_guardrail_only_the_worktree_lists_still_guards_its_file() {
    // Setup
    let repo = Repo::new("own-guardrail");
    repo.commit_on_branch(".agents/guardrails", &format!("{GUARDED}plain.txt\n"));
    let tip = repo.advance(&[("plain.txt", Some("two\n"))]);

    // Execute
    let written = repo.bring(&tip).expect("bring");

    // Assert
    assert_eq!(written, brought(&["plain.txt"]));
}
