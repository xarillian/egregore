//! The daemon messages the agent carrying a pull request's fingerprint when its CI goes red, and otherwise launches
//! one in the checkout carrying that fingerprint or in a new `pr-<number>` worktree. A pull request that belongs to no
//! issue gets no agent.

use crate::support::TestResult;
use crate::support::pickup_fakes::FakeIssue;
use crate::support::repair_factory::{Factory, Fault, Forge, HEAD_SHA, HOLD, RUN_URL, ServedPullRequest, minted};
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::ports::{
    LedgerStore, RepoId, StateStore as _, TriageVerdict, TriageVerdictRecord, WorktreeManager,
};
use egregore_factory_rules::triage::review_rules::{CheckConclusion, REVIEW_TRIAGE};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

#[test]
fn red_pr_messages_the_done_agent_carrying_its_fingerprint_once_and_respects_attempt_cap_across_restart() -> TestResult
{
    let (factory, fingerprint) = Factory::fingerprinted("ci-msg-wt", 22, "egregore/issue-22")?;
    let wt = factory.add_worktree("issue-22", "egregore/issue-22", &fingerprint)?;
    factory.set_terminals(&[("t22", &wt, "done", Some(&fingerprint))])?;

    let first = factory.pass(&factory.ledger()?, 1)?;
    assert_eq!(first.repaired_prs, vec![22]);
    assert_eq!(factory.launches()?, Vec::<String>::new());

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t22 "), "{}", sends[0]);
    assert!(sends[0].contains("acme/app pull request #22"), "{}", sends[0]);
    assert!(sends[0].contains(HEAD_SHA), "{}", sends[0]);
    assert!(sends[0].contains("`CI`"), "{}", sends[0]);
    assert!(sends[0].contains(RUN_URL), "{}", sends[0]);

    let messages = factory.log_messages()?;
    assert!(
        messages.iter().any(|m| m == &format!("PR 22 told: terminal t22 (CI failed in {RUN_URL}) [app]")),
        "{messages:?}"
    );

    let reopened = factory.ledger()?;
    assert_eq!(reopened.ci_repair_attempts(&RepoId::parse("acme/app")?, 22, HEAD_SHA)?, 1);

    // Re-running with the reopened ledger hits the manifest's [ci] max_repair_attempts = 1 and sends no second
    // message.
    let second = factory.pass(&reopened, 1)?;
    assert!(second.repaired_prs.is_empty());
    assert_eq!(factory.sends()?.len(), 1);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_red_pull_request_that_belongs_to_no_issue_gets_no_message_no_agent_and_no_worktree() -> TestResult {
    // A hand-made pull request checked out in the main checkout, with an idle hand-started agent beside it.
    let factory = Factory::new("ci-unfingerprinted", 25, "hand/ci-fix", "Fixes the build.")?;
    factory.repo.git(&["checkout", "--quiet", "-b", "hand/ci-fix"])?;
    let subdir = factory.main_checkout.join(".agents");
    factory.set_terminals(&[("t-hand", &subdir, "idle", None)])?;
    let ledger = factory.ledger()?;

    let summary = factory.pass(&ledger, 2)?;

    assert!(summary.repaired_prs.is_empty());
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert!(!factory.main_checkout.join(".agents/worktrees/pr-25").exists());
    assert_eq!(ledger.ci_repair_attempts(&RepoId::parse("acme/app")?, 25, HEAD_SHA)?, 0);
    Ok(())
}

#[test]
fn a_marker_copied_into_a_pull_request_the_ledger_never_minted_gets_no_agent() -> TestResult {
    let copied = minted(26)?;
    let factory = Factory::new("ci-copied-marker", 26, "hand/copied", &copied.marker())?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert!(summary.repaired_prs.is_empty());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert!(!factory.main_checkout.join(".agents/worktrees/pr-26").exists());
    Ok(())
}

#[test]
fn busy_agent_holds_repair_until_a_later_pass_when_it_becomes_idle() -> TestResult {
    let (factory, fingerprint) = Factory::fingerprinted("ci-busy-wait", 28, "egregore/issue-28")?;
    let wt = factory.add_worktree("issue-28", "egregore/issue-28", &fingerprint)?;
    let ledger = factory.ledger()?;

    factory.set_terminals(&[("t-busy", &wt, "working", Some(&fingerprint))])?;
    let first = factory.pass(&ledger, 2)?;
    assert!(first.repaired_prs.is_empty());
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert_eq!(ledger.ci_repair_attempts(&RepoId::parse("acme/app")?, 28, HEAD_SHA)?, 0);

    factory.set_terminals(&[("t-busy", &wt, "idle", Some(&fingerprint))])?;
    let second = factory.pass(&ledger, 2)?;
    assert_eq!(second.repaired_prs, vec![28]);
    assert_eq!(factory.sends()?.len(), 1);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert_eq!(ledger.ci_repair_attempts(&RepoId::parse("acme/app")?, 28, HEAD_SHA)?, 1);
    Ok(())
}

#[test]
fn with_no_live_agent_the_repair_launches_in_the_worktree_carrying_its_fingerprint() -> TestResult {
    let (factory, fingerprint) = Factory::fingerprinted("ci-fallback-wt", 30, "egregore/issue-30")?;
    let wt = factory.add_worktree("issue-30", "egregore/issue-30", &fingerprint)?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert_eq!(summary.repaired_prs, vec![30], "{:?}", factory.log_messages()?);
    assert_eq!(factory.sends()?, Vec::<String>::new());
    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?}");
    assert!(launches[0].contains(&format!("--cwd {}", wt.display())), "{}", launches[0]);
    assert!(launches[0].contains("--name (PR #30) Fix #30 "), "repair heading: {}", launches[0]);
    assert!(launches[0].contains("--autocompact 230000 "), "the repair role's limit: {}", launches[0]);
    assert!(launches[0].contains(&format!("--label {FINGERPRINT_LABEL}={fingerprint}")), "{}", launches[0]);
    assert!(launches[0].contains(".\n\n<!-- egregore:agent issue-30 -->"), "{}", launches[0]);
    assert!(!factory.main_checkout.join(".agents/worktrees/pr-30").exists());
    Ok(())
}

#[test]
fn an_agent_that_stopped_on_an_error_keeps_its_work_so_no_second_agent_starts_beside_it() -> TestResult {
    let (factory, fingerprint) = Factory::fingerprinted("ci-errored", 32, "egregore/issue-32")?;
    let wt = factory.add_worktree("issue-32", "egregore/issue-32", &fingerprint)?;
    factory.set_terminals(&[("t-err", &wt, "error", Some(&fingerprint))])?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert!(summary.repaired_prs.is_empty());
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    let messages = factory.log_messages()?;
    let waiting = "#32 wait: agent t-err carries its fingerprint and stopped on an error. \
                   Close it to free the work [app]";
    assert!(messages.iter().any(|m| m == waiting), "{messages:?}");
    Ok(())
}

#[test]
fn a_fingerprinted_pull_request_with_no_checkout_gets_a_worktree_at_its_pushed_head() -> TestResult {
    let (factory, fingerprint) = Factory::fingerprinted("ci-pr-worktree", 31, "feature/x")?;
    let pushed = factory.push_branch("feature/x")?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert_eq!(summary.repaired_prs, vec![31], "{:?}", factory.log_messages()?);
    let wt = factory.main_checkout.join(".agents/worktrees/pr-31");
    let in_wt = |args: &[&str]| -> TestResult<String> {
        let out = std::process::Command::new("git").args(args).current_dir(&wt).output()?;
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    };
    assert_eq!(in_wt(&["rev-parse", "HEAD"])?, pushed);
    assert_eq!(in_wt(&["rev-parse", "--abbrev-ref", "@{upstream}"])?, "origin/feature/x");
    assert_eq!(LocalWorktreeManager.read_fingerprint(&wt)?, Some(fingerprint.clone()));
    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?}");
    assert!(launches[0].contains(&format!("--cwd {}", wt.display())), "{}", launches[0]);
    assert!(launches[0].contains(&format!("--label {FINGERPRINT_LABEL}={fingerprint}")), "{}", launches[0]);
    Ok(())
}

#[test]
fn a_red_gitlab_merge_request_reaches_the_agent_carrying_its_fingerprint() -> TestResult {
    let (factory, fingerprint) = Factory::fingerprinted_on(Forge::GitLab, "ci-gitlab", 40, "egregore/issue-40")?;
    let wt = factory.add_worktree("issue-40", "egregore/issue-40", &fingerprint)?;
    factory.set_terminals(&[("t40", &wt, "idle", Some(&fingerprint))])?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert_eq!(summary.repaired_prs, vec![40], "{:?}", factory.log_messages()?);
    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t40 "), "{}", sends[0]);
    assert!(sends[0].contains(RUN_URL), "{}", sends[0]);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_gitlab_head_that_review_triage_holds_gets_a_repair_only_when_a_job_of_its_own_failed() -> TestResult {
    // Setup
    let (factory, fingerprint) = Factory::fingerprinted_on(Forge::GitLab, "ci-gitlab-held", 40, "egregore/issue-40")?;
    let wt = factory.add_worktree("issue-40", "egregore/issue-40", &fingerprint)?;
    factory.set_terminals(&[("t40", &wt, "idle", Some(&fingerprint))])?;
    let ledger = factory.ledger()?;
    let acme = RepoId::parse("acme/app")?;
    ledger.record_triage_verdict(&TriageVerdictRecord {
        repo: acme.clone(),
        verdict: TriageVerdict::Review {
            number: 40,
            head_sha: HEAD_SHA.to_owned(),
            conclusion: CheckConclusion::ActionRequired,
            description: HOLD.to_owned(),
        },
        reasons: Vec::new(),
        classifiers: Vec::new(),
    })?;

    // Execute
    factory.fail_gitlab_jobs(&[REVIEW_TRIAGE]);
    let held = factory.pass(&ledger, 2)?;
    let attempts_on_the_hold = ledger.ci_repair_attempts(&acme, 40, HEAD_SHA)?;
    let states: Vec<_> = ledger.changes_after(0)?.into_iter().filter_map(|change| change.entry.new).collect();
    factory.fail_gitlab_jobs(&["test", REVIEW_TRIAGE]);
    let held_and_failed = factory.pass(&ledger, 2)?;

    // Assert
    assert_eq!((held.repaired_prs, attempts_on_the_hold), (vec![], 0));
    assert!(states.contains(&format!("review triage holds it: {HOLD}")), "{states:?}");
    assert_eq!(held_and_failed.repaired_prs, [40], "{:?}", factory.log_messages()?);
    Ok(())
}

#[test]
fn a_red_gitlab_merge_request_opened_by_hand_gets_an_agent_only_when_its_issue_passes_the_filter() -> TestResult {
    // Setup
    let hand_opened = |number: u64, branch: &str, issue: u64| {
        ServedPullRequest::new(number, branch, &format!("Closes #{issue}"), Fault::FailedCi)
    };
    let factory = Factory::serving(
        Forge::GitLab,
        "ci-gitlab-bare",
        vec![hand_opened(41, "hand/inside", 7), hand_opened(42, "hand/outside", 8)],
        vec![
            FakeIssue { claimed: true, ..FakeIssue::passing(7) },
            FakeIssue { claimed: true, labels: vec!["human"], ..FakeIssue::passing(8) },
        ],
    )?;
    factory.push_branch("hand/inside")?;
    factory.push_branch("hand/outside")?;

    // Execute
    let summary = factory.pass(&factory.ledger()?, 2)?;

    // Assert
    assert_eq!(summary.repaired_prs, vec![41], "{:?}", factory.log_messages()?);
    assert_eq!(factory.launches()?.len(), 1);
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert!(factory.pull_request_worktree(41).exists());
    assert!(!factory.pull_request_worktree(42).exists());
    Ok(())
}

#[test]
fn fetched_job_log_tail_appears_cleaned_in_the_ci_repair_prompt() -> TestResult {
    // Setup
    let (factory, fingerprint) = Factory::fingerprinted("ci-log-tail", 30, "egregore/issue-30")?;
    factory.add_worktree("issue-30", "egregore/issue-30", &fingerprint)?;

    // Execute
    let summary = factory.pass(&factory.ledger()?, 2)?;

    // Assert
    assert_eq!(summary.repaired_prs, vec![30], "{:?}", factory.log_messages()?);
    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?}");
    let prompt = &launches[0];
    assert!(prompt.contains("## Failed job logs"), "{prompt}");
    assert!(prompt.contains("### test"), "{prompt}");
    assert!(prompt.contains("    assertion `left == right` failed"), "{prompt}");
    assert!(prompt.contains("##[error]Process completed with exit code 1."), "{prompt}");
    assert!(!prompt.contains("### lint"), "{prompt}");
    assert!(!prompt.contains('\u{1b}'), "{prompt}");
    assert!(!prompt.contains("2026-12-08T"), "{prompt}");
    assert!(!prompt.contains("Post job cleanup."), "{prompt}");
    let log_errors: Vec<_> = factory.log_messages()?.into_iter().filter(|m| m.contains("read CI job logs")).collect();
    assert!(log_errors.is_empty(), "{log_errors:?}");
    Ok(())
}

#[test]
fn failed_job_log_fetch_falls_back_to_run_url_and_logs_one_line() -> TestResult {
    // Setup
    let (factory, fingerprint) = Factory::fingerprinted("ci-log-fail", 30, "egregore/issue-30")?;
    factory.fail_job_logs();
    factory.add_worktree("issue-30", "egregore/issue-30", &fingerprint)?;

    // Execute
    let summary = factory.pass(&factory.ledger()?, 2)?;

    // Assert
    assert_eq!(summary.repaired_prs, vec![30], "{:?}", factory.log_messages()?);
    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?}");
    let prompt = &launches[0];
    assert!(prompt.contains(RUN_URL), "{prompt}");
    assert!(!prompt.contains("Failed job logs"), "{prompt}");
    assert!(!prompt.contains("{{failed_job_logs}}"), "{prompt}");
    let log_errors: Vec<_> =
        factory.log_messages()?.into_iter().filter(|m| m.starts_with("read CI job logs fault:")).collect();
    assert_eq!(log_errors.len(), 1, "{log_errors:?}");
    Ok(())
}
