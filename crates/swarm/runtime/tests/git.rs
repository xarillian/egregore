//! What the local git and rule-command adapters do in real repositories with real processes.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use egregore_config::config::ForgeKind;
use egregore_contracts::WorktreeManager as _;
use egregore_contracts::git::{GitInspector as _, HoldReason, RuleRunner};
use egregore_swarm_runtime::git::{LocalGit, LocalRuleRunner, TimedRuleRunner};
use egregore_swarm_runtime::review_rules_dir;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use egregore_test_support::git::TempRepo;
use egregore_test_support::write_executable;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const BRANCH: &str = "egregore/issue-12";

/// A checkout with a bare `origin`, whose `main` holds `lib.rs` as `one` and whose [`BRANCH`] changes it to `two`.
struct Project {
    origin: TempRepo,
    work: TempRepo,
    state: TempRepo,
    base: String,
    head: String,
}

impl Project {
    fn new(prefix: &str) -> TestResult<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let work = TempRepo::new(prefix)?;
        work.write("lib.rs", "one\n")?;
        let base = work.init_git_with_base("main")?;
        work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        work.git(&["push", "--quiet", "origin", "main"])?;
        work.write("lib.rs", "two\n")?;
        let head = work.commit_branch(BRANCH, "feat: change it")?;
        work.git(&["checkout", "--quiet", "main"])?;
        Ok(Self { origin, work, state: TempRepo::new(&format!("{prefix}-state"))?, base, head })
    }
}

#[test]
fn a_kept_clone_follows_the_default_branch_and_drops_what_a_rule_command_left() -> TestResult {
    // Setup
    let project = Project::new("clone")?;
    let git = LocalGit::for_forge(ForgeKind::GitHub);
    let clone = project.state.path.join("clone");
    let check_out = |tip: &str| git.check_out_tip(&clone, &project.work.path, "main", tip);
    check_out(&project.base)?;
    std::fs::write(clone.join("lib.rs"), "edited\n")?;
    std::fs::write(clone.join("left.txt"), "left\n")?;
    for lock in ["index.lock", "config.lock", "refs/remotes/origin/main.lock"] {
        std::fs::write(clone.join(".git").join(lock), "")?;
    }
    project.work.git(&["push", "--quiet", "origin", &format!("{BRANCH}:main")])?;

    // Execute
    check_out(&project.head)?;
    let unknown = check_out("0123456789012345678901234567890123456789");

    // Assert
    assert_eq!(std::fs::read_to_string(clone.join("lib.rs"))?, "two\n");
    assert!(!clone.join("left.txt").exists());
    assert!(unknown.is_err(), "a tip that origin does not hold is refused");
    Ok(())
}

#[test]
fn a_clone_refuses_a_tip_that_only_another_branch_of_origin_holds() -> TestResult {
    // Setup
    let project = Project::new("clone-branch")?;
    project.work.git(&["push", "--quiet", "origin", BRANCH])?;
    let git = LocalGit::for_forge(ForgeKind::GitHub);
    let clone = project.state.path.join("clone");
    git.check_out_tip(&clone, &project.work.path, BRANCH, &project.head)?;

    // Execute
    let refused = git.check_out_tip(&clone, &project.work.path, "main", &project.head);

    // Assert
    let error = refused.err().ok_or("a tip outside `main` was checked out")?.to_string();
    assert!(error.contains("`main` on origin does not hold"), "{error}");
    Ok(())
}

#[test]
fn a_kept_clone_reaches_origin_with_the_checkouts_own_settings_and_takes_no_others() -> TestResult {
    // Setup
    let project = Project::new("transport")?;
    let git = LocalGit::for_forge(ForgeKind::GitLab);
    let clone = project.state.path.join("clone");
    let settings = || std::fs::read_to_string(clone.join(".git/transport"));
    project.work.git(&["config", "--add", "credential.helper", ""])?;
    project.work.git(&["config", "--add", "credential.helper", "!echo password=local"])?;
    project.work.git(&["config", "core.sshCommand", "ssh -i deploy_key"])?;
    project.work.git(&["config", "core.fsmonitor", "./watch.sh"])?;

    // Execute
    git.check_out_tip(&clone, &project.work.path, "main", &project.base)?;
    let copied = settings()?;
    let in_force = Command::new("git")
        .args(["config", "--local", "--includes", "core.sshCommand"])
        .current_dir(&clone)
        .output()?;
    project.work.git(&["config", "--unset", "core.sshCommand"])?;
    git.check_out_tip(&clone, &project.work.path, "main", &project.base)?;
    let after_removal = settings()?;

    // Assert
    assert_eq!(String::from_utf8(in_force.stdout)?.trim(), "ssh -i deploy_key");
    assert_eq!(copied.matches("helper = ").count(), 2, "{copied}");
    assert!(copied.contains("password=local") && !copied.contains("watch.sh"), "{copied}");
    assert!(after_removal.contains("password=local") && !after_removal.contains("deploy_key"), "{after_removal}");
    Ok(())
}

#[test]
fn the_refs_of_a_pull_request_are_fetched_from_where_each_forge_serves_them() -> TestResult {
    let served = [
        (ForgeKind::GitHub, "refs/pull/7/head"),
        (ForgeKind::Forgejo, "refs/pull/7/head"),
        (ForgeKind::GitLab, "refs/merge-requests/7/head"),
    ];
    for (forge, served_at) in served {
        // Setup
        let project = Project::new("pr-refs")?;
        project.work.git(&["push", "--quiet", "origin", &format!("{BRANCH}:{served_at}")])?;

        // Execute
        LocalGit::for_forge(forge).fetch_pr_refs(&project.work.path, "main", 7)?;

        // Assert
        let fetched = project.work.git(&["rev-parse", "refs/triage/base", "refs/triage/head"])?;
        assert_eq!(fetched, format!("{}\n{}", project.base, project.head), "{forge:?}");
        assert_eq!(project.origin.git(&["rev-parse", served_at])?, project.head);
    }
    Ok(())
}

#[test]
fn a_rule_command_judges_the_change_it_is_given_and_its_failure_is_an_error_with_or_without_a_time_limit() -> TestResult
{
    // Setup
    let dir = TempRepo::new("rules")?;
    write_executable(&dir.path.join("hold.sh"), "#!/bin/sh\necho \"{\\\"reason\\\":\\\"$1 to $2\\\"}\"\n")?;
    write_executable(&dir.path.join("fail.sh"), "#!/bin/sh\necho 'no such base' >&2\nexit 3\n")?;
    let timed = TimedRuleRunner { time_limit: Duration::from_secs(30), output_dir: dir.path.join("output") };
    let runners: [&dyn RuleRunner; 2] = [&LocalRuleRunner, &timed];

    for runner in runners {
        // Execute
        let judged = |command: &[String]| runner.run_review_rules(&dir.path, command, "base", "head");
        let held = judged(&["./hold.sh".to_owned()])?;
        let failed = judged(&["./fail.sh".to_owned()]);
        let without_a_command = judged(&[])?;

        // Assert
        assert_eq!(held, [HoldReason { reason: "base to head".to_owned(), findings: Vec::new() }]);
        let error = failed.err().ok_or("a failed command judged the change")?.to_string();
        assert!(error.contains("`./fail.sh` exited with") && error.contains("no such base"), "{error}");
        assert_eq!(without_a_command, []);
    }
    Ok(())
}

#[test]
fn a_rule_command_past_its_time_limit_fails_and_leaves_no_process() -> TestResult {
    // Setup
    let dir = TempRepo::new("slow-rules")?;
    write_executable(&dir.path.join("slow.sh"), "#!/bin/sh\nsleep 300 &\necho $! > child.pid\nwait\n")?;
    let rules = TimedRuleRunner { time_limit: Duration::from_millis(500), output_dir: dir.path.join("output") };

    // Execute
    let judged = rules.run_review_rules(&dir.path, &["./slow.sh".to_owned()], "base", "head");

    // Assert
    let error = judged.err().ok_or("the slow command judged the change")?.to_string();
    assert!(error.contains("`./slow.sh` did not finish"), "{error}");
    let child = std::fs::read_to_string(dir.path.join("child.pid"))?;
    assert!(ends(child.trim()), "the command's child {child} still runs");
    Ok(())
}

/// Returns whether process `pid` ends within two seconds. A zombie nobody has reaped yet has ended.
fn ends(pid: &str) -> bool {
    let stat = Path::new("/proc").join(pid).join("stat");
    (0..40).any(|_| {
        let ended = std::fs::read_to_string(&stat).map_or(true, |stat| stat.contains(") Z "));
        if !ended {
            std::thread::sleep(Duration::from_millis(50));
        }
        ended
    })
}

#[test]
fn the_clones_of_the_review_rules_go_in_a_folder_of_egregores_own() -> TestResult {
    // Execute
    let clones = review_rules_dir()?;

    // Assert
    assert!(clones.ends_with("egregore/review-rules"), "{}", clones.display());
    Ok(())
}

#[test]
fn a_reviewer_gets_a_copy_of_the_change_with_the_commit_it_started_from_until_the_copy_is_removed() -> TestResult {
    // Setup
    let project = Project::new("review-copy")?;
    project.work.git(&["fetch", "--quiet", "origin"])?;
    let copy = project.state.path.join("one");

    // Execute
    let base = LocalWorktreeManager.copy_commit(&project.work.path, &project.head, "main", &copy)?;
    let copied = std::fs::read_to_string(copy.join("lib.rs"))?;
    LocalWorktreeManager.remove_copy(&copy)?;
    let is_left = copy.exists();
    LocalWorktreeManager.remove_copy(&copy)?;

    // Assert
    assert_eq!((base, copied.as_str(), is_left), (project.base.clone(), "two\n", false));
    Ok(())
}

#[test]
fn a_copy_that_cannot_be_removed_is_an_error() -> TestResult {
    // Setup
    let state = TempRepo::new("review-copy-file")?;
    state.write("one", "")?;

    // Execute
    let removed = LocalWorktreeManager.remove_copy(&state.path.join("one"));

    // Assert
    assert!(removed.is_err(), "{removed:?}");
    Ok(())
}

#[test]
fn the_copies_for_reviewers_go_in_a_folder_of_egregores_own() -> TestResult {
    // Execute
    let copies = LocalWorktreeManager.review_copies_dir()?;

    // Assert
    assert!(copies.ends_with("egregore/reviews"), "{}", copies.display());
    Ok(())
}
