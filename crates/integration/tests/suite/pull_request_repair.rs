//! The daemon repairs the failed CI and the conflicts of every pull request whose issue passes `[pickup]`, whether a
//! person or an agent opened it, and starts no agent on any other (#747).

use egregore_contracts::ISSUE_ENV;
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::fingerprint::{Fingerprint, with_marker};
use egregore_factory_rules::ports::{IssueId, LedgerStore, PullRequestOrigin, RepoId, WorktreeManager};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

use crate::support::pickup_fakes::FakeIssue;
use crate::support::repair_factory::{Factory, Fault, FilterQuery, Forge, ServedPullRequest, minted};
use crate::support::{TestResult, git_in};

/// Address the fake `hc` gives each agent it launches.
const LAUNCHED: &str = "t7r";
const BY_HAND: &str = "hand/fix";

fn acme() -> TestResult<RepoId> {
    Ok(RepoId::parse("acme/app")?)
}

/// Returns issue `number`, which an agent or a person works on, and which passes the filter.
fn in_progress(number: u64) -> FakeIssue {
    FakeIssue { claimed: true, ..FakeIssue::passing(number) }
}

fn closes(number: u64, head_ref: &str, issue: u64, fault: Fault) -> ServedPullRequest {
    ServedPullRequest::new(number, head_ref, &format!("Closes #{issue}"), fault)
}

fn factory(prefix: &str, pull_requests: Vec<ServedPullRequest>, issues: Vec<FakeIssue>) -> TestResult<Factory> {
    Factory::serving(Forge::GitHub, prefix, pull_requests, issues)
}

/// Runs passes until the attempts on pull request 50 run out: the first launches one agent in `pr-50` at `pushed`, the
/// second messages that agent once it is idle, and the third does nothing. Returns the fingerprint the agent carries.
fn assert_repaired_until_attempts_run_out(factory: &Factory, pushed: &str, head_ref: &str) -> TestResult<Fingerprint> {
    let ledger = factory.ledger()?;
    let worktree = factory.pull_request_worktree(50);

    factory.pass(&ledger, 2)?;
    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?} {:?}", factory.log_messages()?);
    assert_eq!(git_in(&worktree, &["rev-parse", "HEAD"])?, pushed);
    assert_eq!(git_in(&worktree, &["rev-parse", "--abbrev-ref", "@{upstream}"])?, format!("origin/{head_ref}"));
    let fingerprint = LocalWorktreeManager.read_fingerprint(&worktree)?.ok_or("the worktree has a fingerprint")?;
    for part in [
        format!("--cwd {}", worktree.display()),
        format!("--label {FINGERPRINT_LABEL}={fingerprint}"),
        format!("{ISSUE_ENV}=#7"),
    ] {
        assert!(launches[0].contains(&part), "{part} missing from {}", launches[0]);
    }

    factory.set_terminals(&[(LAUNCHED, &worktree, "idle", Some(&fingerprint))])?;
    factory.pass(&ledger, 2)?;
    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?} {:?}", factory.log_messages()?);
    assert!(sends[0].starts_with(LAUNCHED) && sends[0].contains("pull request #50"), "{}", sends[0]);

    factory.pass(&ledger, 2)?;
    assert_eq!((factory.launches()?.len(), factory.sends()?.len()), (1, 1), "the attempts are used up");
    Ok(fingerprint)
}

fn assert_hand_opened_pull_request_is_repaired(prefix: &str, fault: Fault) -> TestResult {
    let factory = factory(prefix, vec![closes(50, BY_HAND, 7, fault)], vec![in_progress(7)])?;
    let pushed = factory.push_branch(BY_HAND)?;

    let fingerprint = assert_repaired_until_attempts_run_out(&factory, &pushed, BY_HAND)?;

    let ledger = factory.ledger()?;
    assert_eq!(ledger.pull_request_fingerprints(&acme()?)?, [(50, fingerprint)]);
    assert_eq!(ledger.fingerprints(&acme()?, Default::default())?, [], "the issue gets no fingerprint");
    Ok(())
}

#[test]
fn a_hand_opened_pull_request_with_failed_ci_is_repaired_in_a_new_worktree() -> TestResult {
    assert_hand_opened_pull_request_is_repaired("repair-hand-ci", Fault::FailedCi)
}

#[test]
fn a_hand_opened_pull_request_with_a_conflict_is_repaired_in_a_new_worktree() -> TestResult {
    assert_hand_opened_pull_request_is_repaired("repair-hand-conflict", Fault::Conflict)
}

/// The label is gone from the issue, since an issue whose fingerprint is stored passed the filter when it was claimed.
fn assert_factory_pull_request_is_repaired(prefix: &str, fault: Fault) -> TestResult {
    let (branch, issues_own) = ("egregore/issue-7", minted(7)?);
    let pr = ServedPullRequest::new(50, branch, &with_marker("Closes #7", &issues_own), fault);
    let factory = factory(prefix, vec![pr], vec![FakeIssue { labels: Vec::new(), ..in_progress(7) }])?;
    factory.ledger()?.record_fingerprint(&acme()?, &IssueId::GitHub(7), &issues_own)?;
    let pushed = factory.push_branch(branch)?;

    let carried = assert_repaired_until_attempts_run_out(&factory, &pushed, branch)?;

    assert_eq!(carried, issues_own);
    assert_eq!(factory.ledger()?.pull_request_fingerprints(&acme()?)?, []);
    Ok(())
}

#[test]
fn a_factory_pull_request_with_failed_ci_whose_worktree_is_gone_is_repaired_with_its_issues_fingerprint() -> TestResult
{
    assert_factory_pull_request_is_repaired("repair-gone-ci", Fault::FailedCi)
}

#[test]
fn a_factory_pull_request_with_a_conflict_whose_worktree_is_gone_is_repaired_with_its_issues_fingerprint() -> TestResult
{
    assert_factory_pull_request_is_repaired("repair-gone-conflict", Fault::Conflict)
}

/// Asserts that a pass over `pull_requests` starts and messages no agent, and leaves no worktree or fingerprint.
fn assert_no_agent(prefix: &str, pull_requests: &[ServedPullRequest], issues: &[FakeIssue]) -> TestResult {
    for fault in [Fault::FailedCi, Fault::Conflict] {
        let faulty = pull_requests.iter().map(|pr| ServedPullRequest { fault, ..pr.clone() }).collect();
        let factory = factory(prefix, faulty, issues.to_vec())?;
        for pr in pull_requests {
            factory.push_branch(&pr.head_ref)?;
        }

        factory.pass(&factory.ledger()?, 2)?;

        assert_eq!(factory.launches()?, Vec::<String>::new(), "{fault:?}");
        assert_eq!(factory.sends()?, Vec::<String>::new(), "{fault:?}");
        assert!(pull_requests.iter().all(|pr| !factory.pull_request_worktree(pr.number).exists()), "{fault:?}");
        assert_eq!(factory.ledger()?.pull_request_fingerprints(&acme()?)?, [], "{fault:?}");
    }
    Ok(())
}

#[test]
fn a_pull_request_whose_issue_lacks_the_label_gets_no_agent_whether_or_not_the_issue_is_claimed() -> TestResult {
    let unlabelled = |claimed| FakeIssue { claimed, labels: Vec::new(), ..FakeIssue::passing(7) };
    let pr = [closes(50, BY_HAND, 7, Fault::Nothing)];

    assert_no_agent("repair-unlabelled", &pr, &[unlabelled(false)])?;
    assert_no_agent("repair-unlabelled-claimed", &pr, &[unlabelled(true)])
}

#[test]
fn a_pull_request_that_belongs_to_no_open_issue_gets_no_agent() -> TestResult {
    let bare = ServedPullRequest::new(50, BY_HAND, "Fixes the build.", Fault::Nothing);

    assert_no_agent("repair-no-issue", &[bare], &[in_progress(7)])?;
    assert_no_agent("repair-closed-issue", &[closes(50, BY_HAND, 6, Fault::Nothing)], &[in_progress(7)])
}

#[test]
fn a_pull_request_from_a_fork_gets_no_agent_with_or_without_a_copied_marker() -> TestResult {
    let plain = ServedPullRequest { origin: PullRequestOrigin::Fork, ..closes(50, BY_HAND, 7, Fault::Nothing) };
    let marked = ServedPullRequest { body: with_marker(&plain.body, &minted(7)?), ..plain.clone() };

    assert_no_agent("repair-fork", &[plain], &[in_progress(7)])?;
    assert_no_agent("repair-fork-marked", &[marked], &[in_progress(7)])
}

#[test]
fn a_pull_request_with_an_unknown_or_shared_marker_gets_no_agent() -> TestResult {
    let body = with_marker("Closes #7", &minted(7)?);
    let marked = |number, branch| ServedPullRequest::new(number, branch, &body, Fault::Nothing);

    assert_no_agent("repair-unknown-marker", &[marked(50, BY_HAND)], &[in_progress(7)])?;
    assert_no_agent("repair-shared-marker", &[marked(50, BY_HAND), marked(51, "hand/copy")], &[in_progress(7)])
}

#[test]
fn a_failed_filter_query_logs_a_fault_and_the_next_good_pass_launches() -> TestResult {
    // Setup
    let factory = factory("repair-filter-down", vec![closes(50, BY_HAND, 7, Fault::FailedCi)], vec![in_progress(7)])?;
    factory.push_branch(BY_HAND)?;
    let ledger = factory.ledger()?;
    factory.answer_filter_queries(FilterQuery::Fails);

    // Execute
    let while_down = factory.best_effort_pass(&ledger, 2)?.repaired_prs;
    factory.answer_filter_queries(FilterQuery::Answers);
    let once_up = factory.best_effort_pass(&ledger, 2)?.repaired_prs;

    // Assert
    assert_eq!((while_down, once_up), (Vec::new(), vec![50]));
    let messages = factory.log_messages()?;
    assert!(messages.iter().any(|m| m.starts_with("check issues against pickup fault:")), "{messages:?}");
    Ok(())
}

#[test]
fn a_hand_opened_pull_request_never_reaches_the_idle_factory_agent_of_its_issue() -> TestResult {
    // Setup
    let own = minted(7)?;
    let factory = factory("repair-two-agents", vec![closes(50, BY_HAND, 7, Fault::FailedCi)], vec![in_progress(7)])?;
    factory.push_branch(BY_HAND)?;
    let ledger = factory.ledger()?;
    ledger.record_fingerprint(&acme()?, &IssueId::GitHub(7), &own)?;
    let worktree = factory.add_worktree("issue-7", "egregore/issue-7", &own)?;
    factory.set_terminals(&[("t-factory", &worktree, "idle", Some(&own))])?;

    // Execute
    let summary = factory.pass(&ledger, 2)?;

    // Assert
    assert_eq!(summary.repaired_prs, [50], "{:?}", factory.log_messages()?);
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?.len(), 1);
    assert_ne!(LocalWorktreeManager.read_fingerprint(&factory.pull_request_worktree(50))?, Some(own));
    Ok(())
}

#[test]
fn two_hand_opened_pull_requests_for_one_issue_each_get_their_own_agent_and_worktree() -> TestResult {
    // Setup
    let pull_requests = vec![closes(50, BY_HAND, 7, Fault::FailedCi), closes(51, "hand/other", 7, Fault::FailedCi)];
    let factory = factory("repair-two-prs", pull_requests, vec![in_progress(7)])?;
    factory.push_branch(BY_HAND)?;
    factory.push_branch("hand/other")?;

    // Execute
    factory.pass(&factory.ledger()?, 2)?;

    // Assert
    assert_eq!(factory.launches()?.len(), 2, "{:?}", factory.log_messages()?);
    let carried = |number| LocalWorktreeManager.read_fingerprint(&factory.pull_request_worktree(number));
    let (first, second) = (carried(50)?, carried(51)?);
    assert!(first.is_some() && second.is_some() && first != second, "{first:?} {second:?}");
    Ok(())
}

#[test]
fn a_factory_pull_request_that_lost_its_marker_keeps_its_issues_fingerprint() -> TestResult {
    // Setup
    let (branch, own) = ("egregore/issue-7", minted(7)?);
    let factory = factory("repair-lost-marker", vec![closes(50, branch, 7, Fault::FailedCi)], vec![in_progress(7)])?;
    factory.push_branch(branch)?;
    factory.ledger()?.record_fingerprint(&acme()?, &IssueId::GitHub(7), &own)?;

    // Execute
    factory.pass(&factory.ledger()?, 2)?;

    // Assert
    assert_eq!(LocalWorktreeManager.read_fingerprint(&factory.pull_request_worktree(50))?, Some(own));
    assert_eq!(factory.ledger()?.pull_request_fingerprints(&acme()?)?, []);
    Ok(())
}

#[test]
fn a_branch_whose_worktree_does_not_open_holds_up_no_other_repair() -> TestResult {
    // Setup
    let pull_requests = vec![closes(50, BY_HAND, 7, Fault::FailedCi), closes(51, "hand/other", 7, Fault::FailedCi)];
    let factory = factory("repair-refused", pull_requests, vec![in_progress(7)])?;
    factory.push_branch("hand/other")?;

    // Execute
    let summary = factory.pass(&factory.ledger()?, 2)?;

    // Assert
    let messages = factory.log_messages()?;
    assert_eq!(summary.repaired_prs, [51], "{messages:?}");
    assert!(messages.iter().any(|message| message.contains("open worktree")), "{messages:?}");
    Ok(())
}

#[test]
fn a_marker_copied_into_a_fork_does_not_stop_the_repair_of_the_factory_pull_request() -> TestResult {
    // Setup
    let (branch, own) = ("egregore/issue-7", minted(7)?);
    let body = with_marker("Closes #7", &own);
    let marked = ServedPullRequest::new(50, branch, &body, Fault::FailedCi);
    let copy = ServedPullRequest {
        origin: PullRequestOrigin::Fork,
        ..ServedPullRequest::new(51, "copy", &body, Fault::Nothing)
    };
    let factory = factory("repair-fork-copy", vec![marked, copy], vec![in_progress(7)])?;
    factory.push_branch(branch)?;
    factory.ledger()?.record_fingerprint(&acme()?, &IssueId::GitHub(7), &own)?;

    // Execute
    let summary = factory.pass(&factory.ledger()?, 2)?;

    // Assert
    assert_eq!(summary.repaired_prs, [50], "{:?}", factory.log_messages()?);
    Ok(())
}
