use crate::fingerprint::Fingerprint;
use std::path::Path;

use egregore_contracts::LogTone;

use super::{AgentTerminal, CleanupReason, ClosedTerminal, DaemonEvent, PassTally, QueueStep, verb_and_tone};
use crate::aeon_pause::AeonPause;
use crate::config::{MergeMethod, TriageOnFail};
use crate::daemon::WaitReason;
use crate::daemon::comment_handover::{BranchWork, CommentBatch, SkipReason};
use crate::daemon::conflict_handover::ConflictRepair;
use crate::daemon::effect::PullRequestEvent;
use crate::daemon::merge_queue::BranchUpdateNotice;
use crate::daemon::roles::Role;
use crate::daemon::slots::{HoldReason, SkippedEntry, SlotUse};
use crate::daemon::stall::{LabelledAgent, UsageLimitPause, Work};
use crate::daemon::world::{
    AgentStatusChange, CiBaseline, LabelChange, LabelSubject, PrCiChange, PrHeadMoved, PrOpened,
};
use crate::error::Error;
use crate::labels::Priority;
use crate::ports::{
    AgentStage, CiFailure, CiSummary, CommentKind, CommentTarget, FailedTriageRun, ForgeComment, HeadCi, HeldMessage,
    IssueId, IssueTransition, LabelChangeKind, Mergeability, OpenPullRequest, RepoId, StatusVerdict, UsageLimit,
};
use crate::triage::IssueTriageOutcome;

fn repo(slug: &str) -> RepoId {
    RepoId::parse(slug).expect("slug")
}

fn describe(event: &DaemonEvent<'_>) -> String {
    event.describe(&|secs| format!("<{secs}>"))
}

fn agent() -> AgentTerminal {
    AgentTerminal {
        address: "t42".to_owned(),
        name: "issue-11".to_owned(),
        harness: "claude".to_owned(),
        model: "opus".to_owned(),
        effort: "high".to_owned(),
        branch: "egregore/issue-11".to_owned(),
    }
}

#[test]
fn a_pass_start_names_each_project_it_polls() {
    let projects = [repo("acme/green"), repo("acme/red")];

    assert_eq!(
        describe(&DaemonEvent::PassStarted { projects: &projects }),
        "Pass started, polling acme/green, acme/red."
    );
    assert_eq!(describe(&DaemonEvent::PassStarted { projects: &[] }), "Pass started with no projects to poll.");
}

#[test]
fn a_role_without_context_names_the_project_the_role_and_the_silencing_key() {
    let green = repo("acme/green");

    let in_project = describe(&DaemonEvent::RoleWithoutContext { repo: Some(&green), role: Role::Implementation });
    let outside = describe(&DaemonEvent::RoleWithoutContext { repo: None, role: Role::Aeon });

    assert_eq!(
        in_project,
        "implementation agents in acme/green get only the baseline: neither the machine config nor \
         .agents/egregore.toml has [agents.implementation]. Set no_context = true in either to silence this."
    );
    assert_eq!(
        outside,
        "The aeon gets only the baseline: no project holds the daemon's directory. Add [agents.aeon] to the \
         machine config."
    );
}

#[test]
fn a_pass_end_keeps_the_counts_and_adds_its_duration_and_the_next_pass() {
    let tally = PassTally { launched: 1, repaired: 2, cleaned: 3, paused: 4, rate_limited: 5, active: 6 };

    let looping = DaemonEvent::PassFinished { tally, took_secs: 7, next_pass_at: Some(300), outlook: &[] };
    let once = DaemonEvent::PassFinished { tally, took_secs: 0, next_pass_at: None, outlook: &[] };

    assert_eq!(
        describe(&looping),
        "Pass complete in 7s: 1 launched, 2 repaired, 3 cleaned, 4 paused (default branch red), 5 rate-limited, 6 \
         active. Next pass by <300>."
    );
    assert!(describe(&once).ends_with("6 active. No next pass."), "{}", describe(&once));
}

#[test]
fn a_pass_end_puts_its_outlook_between_the_counts_and_the_next_pass_and_describes_as_one_line() {
    let tally = PassTally { launched: 0, repaired: 0, cleaned: 0, paused: 0, rate_limited: 0, active: 0 };
    let outlook = ["Queue for acme/green: #3 Add a flag: blocked by #2.".to_owned(), "Agents\nsplit.".to_owned()];
    let event = DaemonEvent::PassFinished { tally, took_secs: 1, next_pass_at: Some(300), outlook: &outlook };

    let sentences = event.sentences(&|secs| format!("<{secs}>"));

    assert_eq!(sentences.len(), 4, "{sentences:?}");
    assert!(sentences[0].starts_with("Pass complete in 1s: 0 launched"), "{sentences:?}");
    assert_eq!(
        sentences[1..],
        ["Queue for acme/green: #3 Add a flag: blocked by #2.", "Agents split.", "Next pass by <300>."]
    );
    assert_eq!(describe(&event), sentences.join(" "));
}

#[test]
fn a_label_change_names_its_subject_and_the_actor_when_the_forge_reports_one() {
    let green = repo("acme/green");
    let change = |subject, change, actor: Option<&str>| LabelChange {
        subject,
        label: "egregore:triage".to_owned(),
        change,
        actor: actor.map(str::to_owned),
    };
    let line = |change: &LabelChange| describe(&DaemonEvent::LabelChanged { repo: &green, change });

    assert_eq!(
        line(&change(LabelSubject::Issue(IssueId::GitHub(12)), LabelChangeKind::Removed, Some("github-actions[bot]"))),
        "acme/green#12: egregore:triage removed by github-actions[bot]."
    );
    assert_eq!(
        line(&change(LabelSubject::Issue(IssueId::Linear("OPS-7".to_owned())), LabelChangeKind::Added, None)),
        "acme/green OPS-7: egregore:triage added."
    );
    assert_eq!(
        line(&change(LabelSubject::PullRequest(9), LabelChangeKind::Added, Some("xarillian"))),
        "acme/green pull request #9: egregore:triage added by xarillian."
    );
}

#[test]
fn an_unlisted_issue_joins_its_display_form_to_the_repository() {
    let green = repo("acme/green");
    let unlisted = |issue| describe(&DaemonEvent::IssueUnlisted { repo: &green, issue });

    assert_eq!(unlisted("#12"), "acme/green#12 is no longer listed among open egregore issues.");
    assert_eq!(unlisted("OPS-7"), "acme/green OPS-7 is no longer listed among open egregore issues.");
}

#[test]
fn a_ci_change_names_the_short_head_and_both_states_without_the_old_run_url() {
    let green = repo("acme/green");
    let change = PrCiChange {
        pr_number: 9,
        head_sha: "3f2a9c1d00".to_owned(),
        head_ref: "egregore/issue-9".to_owned(),
        previous: CiBaseline::Head(CiSummary::Failed { run_url: "https://ci.example/runs/1".to_owned() }),
        current: HeadCi::Failed(CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: "https://ci.example/runs/2".to_owned(),
            run_id: None,
            failed_at_epoch_secs: 0,
            has_newer_run: false,
        }),
    };
    let line = |previous| describe(&DaemonEvent::CiChanged { repo: &green, change: &change, previous: Some(previous) });

    let failed = CiSummary::Failed { run_url: "https://ci.example/runs/1".to_owned() };
    let cancelled = CiSummary::Other("cancelled".to_owned());

    assert_eq!(
        line(&failed),
        "CI on acme/green pull request #9 at 3f2a9c1 is now failed in https://ci.example/runs/2 (was failed)."
    );
    assert!(line(&cancelled).ends_with("(was cancelled)."), "{}", line(&cancelled));
    assert!(line(&CiSummary::Unfinished).ends_with("(was unfinished)."), "{}", line(&CiSummary::Unfinished));
}

#[test]
fn a_ci_change_on_a_moved_head_names_only_the_new_state() {
    let green = repo("acme/green");
    let change = PrCiChange {
        pr_number: 167,
        head_sha: "b8c019e0aa".to_owned(),
        head_ref: "egregore/issue-148".to_owned(),
        previous: CiBaseline::OtherHead,
        current: HeadCi::Passed,
    };

    let line = describe(&DaemonEvent::CiChanged { repo: &green, change: &change, previous: None });

    assert_eq!(line, "CI on acme/green pull request #167 at b8c019e is now passed.");
}

#[test]
fn a_failed_triage_line_keeps_one_full_stop_and_one_line_whatever_the_error_ends_with() {
    let green = repo("acme/green");
    let pr = OpenPullRequest {
        number: 151,
        approval: crate::ports::Approval::None,
        title: String::new(),
        head_sha: "sha-151".to_owned(),
        head_ref: "egregore/issue-150".to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        ci: HeadCi::Passed,
        review_triage: None,
        body: String::new(),
        label_actors: Vec::new(),
        mergeable: Mergeability::Clean,
        unresolved_threads: false,
    };
    let run = FailedTriageRun {
        id: 5,
        url: "https://ci.example/5".to_owned(),
        head_sha: "sha-151".to_owned(),
        event: "workflow_run".to_owned(),
        display_title: String::new(),
        pull_requests: Vec::new(),
        created_at_epoch_secs: 1_700,
    };
    let line =
        |error| describe(&DaemonEvent::TriageRunFailed { repo: &green, run: &run, pr: &pr, error, verdict: None });

    assert_eq!(
        line(Some("Error: the diff is too large.\n  Split it.")),
        "Review triage on acme/green pull request #151 failed in https://ci.example/5 (created <1700>): Error: the \
         diff is too large. Split it."
    );
    assert_eq!(
        line(None),
        "Review triage on acme/green pull request #151 failed in https://ci.example/5 (created <1700>)."
    );
}

#[test]
fn an_opened_pull_request_names_its_branch_head_and_the_issue_it_closes() {
    let opened = |issue| PrOpened {
        pr_number: 168,
        head_ref: "egregore/issue-148".to_owned(),
        head_sha: "1a2b3c4d5e".to_owned(),
        issue,
    };

    assert_eq!(
        describe(&DaemonEvent::PrOpened { opened: &opened(Some(148)) }),
        "Pull request #168 (egregore/issue-148) opened at 1a2b3c4 for #148."
    );
    assert_eq!(
        describe(&DaemonEvent::PrOpened { opened: &opened(None) }),
        "Pull request #168 (egregore/issue-148) opened at 1a2b3c4."
    );
}

#[test]
fn a_moved_head_names_the_old_and_new_short_heads() {
    let moved = PrHeadMoved { pr_number: 167, from: "7d1f6e0aa".to_owned(), to: "b8c019eaa".to_owned() };

    assert_eq!(
        describe(&DaemonEvent::PrHeadMoved { moved: &moved }),
        "Pull request #167 moved from 7d1f6e0 to b8c019e."
    );
}

#[test]
fn a_triage_change_names_the_new_verdict() {
    let green = repo("acme/green");
    let verdict = StatusVerdict {
        state: "success".to_owned(),
        description: "Approved by the maintainer".to_owned(),
        creator: Some("github-actions[bot]".to_owned()),
    };
    let bare = StatusVerdict { state: "pending".to_owned(), description: String::new(), creator: None };

    let triage = |verdict| describe(&DaemonEvent::TriageChanged { repo: &green, pr_number: 9, verdict });

    assert_eq!(
        triage(&verdict),
        "Review triage on acme/green pull request #9 is now success: Approved by the maintainer"
    );
    assert_eq!(triage(&bare), "Review triage on acme/green pull request #9 is now pending");
}

#[test]
fn an_agent_change_names_its_terminal_stage_and_work_and_an_error_its_message() {
    let change = |stage: Option<&str>, work: Option<&str>, state: &str, message: Option<&str>| AgentStatusChange {
        address: "t7".to_owned(),
        stage: stage.map(str::to_owned),
        work: work.map(str::to_owned),
        state: state.to_owned(),
        message: message.map(str::to_owned),
    };
    let line = |change: &AgentStatusChange| describe(&DaemonEvent::AgentStateChanged { change });

    assert_eq!(
        line(&change(Some("implement"), Some("#11"), "idle", None)),
        "Agent in terminal t7 (implement, #11) went idle."
    );
    assert_eq!(
        line(&change(Some("repair"), Some("pull request #9"), "done", None)),
        "Agent in terminal t7 (repair, pull request #9) is done."
    );
    assert_eq!(
        line(&change(None, Some("#11"), "error", Some("API overloaded"))),
        "Agent in terminal t7 (#11) hit an error: API overloaded"
    );
    assert_eq!(line(&change(None, None, "error", None)), "Agent in terminal t7 hit an error.");
}

#[test]
fn a_pass_failure_names_the_next_pass_in_loop_mode_or_stopping_in_once_mode() {
    let looping = DaemonEvent::PassFailed { took_secs: 2, next_pass_at: Some(300) };
    let once = DaemonEvent::PassFailed { took_secs: 2, next_pass_at: None };

    assert_eq!(describe(&looping), "Pass failed in 2s. Next pass by <300>.");
    assert_eq!(describe(&once), "Pass failed in 2s. Stopping.");
}

#[test]
fn a_launch_names_the_issue_its_priority_and_the_agent_terminal() {
    let (green, agent) = (repo("acme/green"), agent());
    let launched = |issue_id: &IssueId, priority| {
        describe(&DaemonEvent::AgentLaunched {
            repo: &green,
            issue_id,
            title: "Add a flag",
            priority,
            stage: AgentStage::Implement,
            agent: &agent,
        })
    };

    assert_eq!(
        launched(&IssueId::GitHub(11), Priority::P1),
        "Launched acme/green#11 \"Add a flag\" (p1) in terminal t42 (issue-11) with claude, model opus, effort \
         high, on branch egregore/issue-11."
    );
    assert!(
        launched(&IssueId::Linear("OPS-7".to_owned()), Priority::Unset)
            .starts_with("Launched acme/green OPS-7 \"Add a flag\" (no priority) in terminal t42")
    );
}

#[test]
fn a_spec_launch_says_a_spec_agent_took_the_issue() {
    let (green, agent) = (repo("acme/green"), agent());

    let line = describe(&DaemonEvent::AgentLaunched {
        repo: &green,
        issue_id: &IssueId::GitHub(11),
        title: "Add a flag",
        priority: Priority::P2,
        stage: AgentStage::Spec,
        agent: &agent,
    });

    assert!(line.starts_with("Launched a spec agent for acme/green#11 \"Add a flag\" (p2) in terminal t42"), "{line}");
}

#[test]
fn a_handover_names_the_spec_agents_it_closed_and_the_implementing_agent() {
    let (green, agent) = (repo("acme/green"), agent());
    let handed = |closed: &[String]| {
        describe(&DaemonEvent::SpecHandedOver { repo: &green, issue_id: &IssueId::GitHub(11), closed, agent: &agent })
    };

    assert_eq!(
        handed(&["t7".to_owned()]),
        "Handed the spec of acme/green#11, closing spec agent terminal t7, to an implementing agent in terminal t42 \
         (issue-11) with claude, model opus, effort high, on branch egregore/issue-11."
    );
    assert!(handed(&[]).starts_with("Handed the spec of acme/green#11 to an implementing agent in terminal t42"));
}

#[test]
fn a_spec_submission_names_its_episode_and_commit_and_a_block_its_reason() {
    let green = repo("acme/green");
    let issue_id = IssueId::GitHub(11);

    let submitted =
        describe(&DaemonEvent::SpecSubmitted { repo: &green, issue_id: &issue_id, episode: 2, commit: "abc123" });
    let blocked = describe(&DaemonEvent::SpecBlocked {
        repo: &green,
        issue_id: &issue_id,
        reason: "AC2 contradicts\nthe ledger schema",
    });

    assert_eq!(submitted, "Spec submitted for acme/green#11 in claim episode 2, written against abc123.");
    assert_eq!(blocked, "Spec agent sent acme/green#11 back to under-specified: AC2 contradicts the ledger schema");
}

#[test]
fn a_resolution_names_the_issue_its_label_and_its_episode() {
    let resolved =
        describe(&DaemonEvent::IssueResolved { repo: &repo("acme/app"), issue_id: &IssueId::GitHub(12), episode: 0 });

    assert_eq!(resolved, "Closed acme/app#12 as already solved (duplicate) in claim episode 0.");
}

#[test]
fn a_repair_names_the_pull_request_its_failed_run_and_the_agent_terminal() {
    let (green, agent) = (repo("acme/green"), agent());

    let line = describe(&DaemonEvent::RepairLaunched {
        repo: &green,
        pr_number: 9,
        failed_run_url: "https://ci.example/runs/3",
        agent: &agent,
    });

    assert_eq!(
        line,
        "Repairing acme/green pull request #9, whose CI failed in https://ci.example/runs/3, in terminal t42 \
         (issue-11) with claude, model opus, effort high, on branch egregore/issue-11."
    );
}

#[test]
fn a_repair_message_names_the_terminal_workflow_pull_request_and_run_url() {
    let green = repo("acme/green");

    let with_url = describe(&DaemonEvent::RepairMessaged {
        repo: &green,
        pr_number: 9,
        terminal: "t42",
        workflow_name: "CI",
        failed_run_url: "https://ci.example/runs/3",
    });
    let without_url = describe(&DaemonEvent::RepairMessaged {
        repo: &green,
        pr_number: 9,
        terminal: "t42",
        workflow_name: "CI",
        failed_run_url: "",
    });

    assert_eq!(
        with_url,
        "Told terminal t42 that CI failed on acme/green pull request #9 in https://ci.example/runs/3."
    );
    assert_eq!(without_url, "Told terminal t42 that CI failed on acme/green pull request #9.");
}

#[test]
fn a_base_change_names_the_project_both_pull_requests_and_why() {
    let green = repo("acme/green");

    let line = describe(&DaemonEvent::PullRequestBaseChanged {
        repo: &green,
        pr_number: 105,
        underneath: 87,
        from: "egregore/issue-87",
        to: "main",
    });

    assert_eq!(
        line,
        "Moved acme/green pull request #105 from egregore/issue-87 onto main because pull request #87 under it merged."
    );
}

#[test]
fn a_stacked_hand_over_names_the_terminal_both_pull_requests_and_how_the_one_underneath_ended() {
    let green = repo("acme/green");
    let event = |merged| DaemonEvent::StackedBaseMessaged {
        repo: &green,
        pr_number: 105,
        underneath: 87,
        terminal: "t7",
        merged,
    };

    let merged = describe(&event(Some("abc123")));
    let closed = describe(&event(None));

    assert_eq!(merged, "Told terminal t7 that acme/green pull request #87 under pull request #105 merged as abc123.");
    assert_eq!(
        closed,
        "Told terminal t7 that acme/green pull request #87 under pull request #105 closed without merging."
    );
}

#[test]
fn a_verdict_handover_names_the_pull_request_the_terminal_and_the_new_verdict() {
    let (green, verdict) = (
        repo("acme/green"),
        StatusVerdict {
            state: "success".to_owned(),
            description: "Approved by the maintainer".to_owned(),
            creator: Some("github-actions[bot]".to_owned()),
        },
    );

    let line =
        describe(&DaemonEvent::VerdictHandedOver { repo: &green, pr_number: 106, terminal: "t10p", verdict: &verdict });

    assert_eq!(
        line,
        "Told terminal t10p that review triage on acme/green pull request #106 is now success: Approved by the \
         maintainer"
    );
}

fn forge_comment(id: u64, author: &str, target: CommentTarget) -> ForgeComment {
    ForgeComment {
        id,
        kind: CommentKind::Comment,
        target,
        author: author.to_owned(),
        author_can_write: true,
        body: "Please rebase.".to_owned(),
        url: format!("https://github.com/acme/green/pull/12#c{id}"),
        created_at_epoch_secs: 100,
        location: None,
    }
}

fn batch(work: BranchWork, comments: Vec<ForgeComment>) -> CommentBatch {
    CommentBatch {
        repo: repo("acme/green"),
        branch: "egregore/issue-11".to_owned(),
        work,
        title: String::new(),
        comments,
        fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
    }
}

#[test]
fn a_comment_message_names_the_pull_request_and_issue_the_comment_links_and_the_terminal() {
    let both = batch(
        BranchWork::Issue { issue: IssueId::GitHub(11), pull_request: Some(12) },
        vec![
            forge_comment(1, "xarillian", CommentTarget::PullRequest(12)),
            forge_comment(2, "xarillian", CommentTarget::Issue(11)),
        ],
    );

    let line = describe(&DaemonEvent::CommentsMessaged { batch: &both, terminal: "t42" });

    assert_eq!(
        line,
        "Handed 2 comments on acme/green pull request #12 and issue #11 to terminal t42: \
         https://github.com/acme/green/pull/12#c1, https://github.com/acme/green/pull/12#c2."
    );
}

#[test]
fn a_comment_launch_names_the_issue_the_new_agent_and_the_comment_link() {
    let (agent, one) = (
        agent(),
        batch(
            BranchWork::Issue { issue: IssueId::GitHub(11), pull_request: None },
            vec![forge_comment(3, "xarillian", CommentTarget::Issue(11))],
        ),
    );

    let line = describe(&DaemonEvent::CommentsLaunched { batch: &one, agent: &agent });

    assert_eq!(
        line,
        "Handed 1 comment on acme/green issue #11 to a new agent in terminal t42 (issue-11) with claude, model \
         opus, effort high, on branch egregore/issue-11: https://github.com/acme/green/pull/12#c3."
    );
}

#[test]
fn a_skipped_comment_names_its_link_target_and_why() {
    let green = repo("acme/green");
    let reader = forge_comment(4, "mallory", CommentTarget::PullRequest(12));
    let own = forge_comment(5, "xarillian", CommentTarget::Issue(11));

    let unwritable =
        describe(&DaemonEvent::CommentSkipped { repo: &green, comment: &reader, reason: SkipReason::NoWriteAccess });
    let echoed = describe(&DaemonEvent::CommentSkipped { repo: &green, comment: &own, reason: SkipReason::OwnComment });

    assert_eq!(
        unwritable,
        "Skipped comment https://github.com/acme/green/pull/12#c4 on acme/green pull request #12 by mallory, who \
         lacks write access."
    );
    assert_eq!(
        echoed,
        "Skipped comment https://github.com/acme/green/pull/12#c5 on acme/green issue #11 because it is the agent's \
         own comment."
    );
}

#[test]
fn a_tab_left_unnamed_gives_the_reason_and_a_named_tab_its_name() {
    let agent = agent();

    let pending = describe(&DaemonEvent::TabNotNamed { agent: &agent, reason: "the Herdr app did not answer" });
    let named = describe(&DaemonEvent::TabNamed { address: "t42", name: "hndvrycm" });

    assert_eq!(pending, "Herdr tab of terminal t42 (issue-11) is not named yet: the Herdr app did not answer.");
    assert_eq!(named, "Named the Herdr tab of terminal t42 hndvrycm.");
}

#[test]
fn a_rebuilt_dependency_graph_names_its_project_and_page() {
    let project = repo("acme/app");

    let line = describe(&DaemonEvent::DependencyGraphRebuilt {
        repo: &project,
        drawing: Path::new("/state/graphs/acme/app.json"),
    });

    assert_eq!(line, "Rebuilt the acme/app dependency graph at /state/graphs/acme/app.json.");
}

#[test]
fn a_cleanup_names_the_worktree_its_branch_and_why() {
    let removed = |reason| {
        describe(&DaemonEvent::WorktreeRemoved {
            worktree: Path::new("/wt/issue-1"),
            branch: "egregore/issue-1",
            reason,
            closed: &[],
        })
    };

    assert_eq!(
        removed(CleanupReason::PullRequestMerged),
        "Removed worktree /wt/issue-1 (branch egregore/issue-1) because its pull request merged, \
         closing no agent terminals."
    );
    assert!(removed(CleanupReason::PullRequestClosed).contains("because its pull request was closed,"));
    assert!(removed(CleanupReason::IssueResolved).contains("because its issue was closed as already solved,"));
}

fn closed(address: &str, sigil: Option<&str>, stage: Option<&str>) -> ClosedTerminal {
    ClosedTerminal { address: address.to_owned(), sigil: sigil.map(str::to_owned), stage: stage.map(str::to_owned) }
}

#[test]
fn a_cleanup_names_each_terminal_it_closed_by_address_sigil_and_stage() {
    let terminals = [closed("t13f", Some("lgbp"), Some("implement")), closed("t13g", Some("sprtchkn"), Some("spec"))];

    let line = describe(&DaemonEvent::WorktreeRemoved {
        worktree: Path::new("/wt/issue-131"),
        branch: "egregore/issue-131",
        reason: CleanupReason::PullRequestMerged,
        closed: &terminals,
    });

    assert_eq!(
        line,
        "Removed worktree /wt/issue-131 (branch egregore/issue-131) because its pull request merged, closing \
         implement agent terminal t13f (lgbp) and spec agent terminal t13g (sprtchkn)."
    );
}

#[test]
fn a_cleanup_of_three_terminals_puts_and_before_the_last() {
    let terminals = [closed("t1", None, None), closed("t2", None, None), closed("t3", None, None)];

    let line = describe(&DaemonEvent::WorktreeRemoved {
        worktree: Path::new("/wt/a"),
        branch: "b",
        reason: CleanupReason::IssueResolved,
        closed: &terminals,
    });

    assert!(line.ends_with("closing agent terminal t1, agent terminal t2, and agent terminal t3."), "{line}");
}

#[test]
fn a_terminal_without_sigil_or_stage_is_named_by_address_alone() {
    assert_eq!(closed("t1", None, None).describe(), "agent terminal t1");
    assert_eq!(closed("t1", Some("lgbp"), None).describe(), "agent terminal t1 (lgbp)");
    assert_eq!(closed("t1", None, Some("repair")).describe(), "repair agent terminal t1");
}

#[test]
fn a_failed_teardown_names_the_worktree_and_its_error_and_goes_on_with_the_removal() {
    // Setup
    let error =
        Error::RuleCommand("teardown `docker` exited with exit status: 1; log /r/teardown.log:\nno network".to_owned());

    // Execute
    let line = describe(&DaemonEvent::WorktreeTeardownFailed { worktree: Path::new("/wt/issue-131"), error: &error });

    // Assert
    assert_eq!(
        line,
        "Could not tear down worktree /wt/issue-131: Project rule command error: teardown `docker` exited with exit \
         status: 1; log /r/teardown.log: no network. Removing it anyway."
    );
}

#[test]
fn a_failed_close_names_the_terminal_the_error_and_those_already_closed() {
    let failed = closed("t13g", Some("lgbp"), Some("implement"));
    let earlier = [closed("t13f", Some("sprtchkn"), Some("spec"))];
    let error = Error::TerminalGone("herdr refused".to_owned());

    let line = describe(&DaemonEvent::TerminalCloseFailed {
        terminal: &failed,
        worktree: Path::new("/wt/issue-131"),
        closed: &earlier,
        error: &error,
    });

    assert_eq!(
        line,
        "Could not close implement agent terminal t13g (lgbp) in worktree /wt/issue-131: Terminal gone: herdr refused. \
         Leaving the worktree in place. Already closed: spec agent terminal t13f (sprtchkn)."
    );
}

#[test]
fn a_claim_names_the_labels_it_swapped_or_the_state_it_moved_to() {
    let green = repo("acme/green");
    let labels = IssueTransition::Labels {
        removed: vec!["ready".to_owned()],
        added: vec!["busy".to_owned(), "mine".to_owned()],
    };
    let state = IssueTransition::State { to: "In Progress".to_owned() };
    let claimed =
        |issue_id: &IssueId, transition| describe(&DaemonEvent::IssueClaimed { repo: &green, issue_id, transition });

    assert_eq!(claimed(&IssueId::GitLab(4), &labels), "Relabelled acme/green#4: removed ready, added busy, mine.");
    assert_eq!(claimed(&IssueId::Linear("OPS-7".to_owned()), &state), "Moved acme/green OPS-7 to In Progress.");
}

#[test]
fn an_issue_move_names_the_pull_request_event_and_drops_an_empty_added_clause() {
    let app = repo("acme/app");
    let returned = IssueTransition::Labels {
        removed: vec!["egregore:in-progress".to_owned()],
        added: vec!["egregore:implementation".to_owned()],
    };
    let held = IssueTransition::Labels { removed: vec!["egregore:in-progress".to_owned()], added: Vec::new() };
    let reclaimed = IssueTransition::Labels {
        removed: vec!["egregore:implementation".to_owned()],
        added: vec!["egregore:in-progress".to_owned()],
    };
    let state = IssueTransition::State { to: "Todo".to_owned() };
    let review = IssueTransition::State { to: "In review".to_owned() };
    let relabelled = |cause, transition| {
        describe(&DaemonEvent::IssueMoved {
            repo: &app,
            issue_id: &IssueId::GitHub(53),
            pr_number: 74,
            cause,
            transition,
        })
    };

    assert_eq!(
        relabelled(PullRequestEvent::ClosedUnmerged, &returned),
        "Relabelled acme/app#53 because pull request #74 closed without merging: removed egregore:in-progress, added \
         egregore:implementation."
    );
    assert_eq!(
        relabelled(PullRequestEvent::ClosedUnmerged, &held),
        "Relabelled acme/app#53 because pull request #74 closed without merging: removed egregore:in-progress."
    );
    assert_eq!(
        relabelled(PullRequestEvent::Reopened, &reclaimed),
        "Relabelled acme/app#53 because pull request #74 reopened: removed egregore:implementation, added \
         egregore:in-progress."
    );
    assert_eq!(
        relabelled(PullRequestEvent::Reopened, &state),
        "Moved acme/app#53 to Todo because pull request #74 reopened."
    );
    assert_eq!(
        relabelled(PullRequestEvent::AwaitsReview, &review),
        "Moved acme/app#53 to In review because pull request #74 waits for review."
    );
}

#[test]
fn a_triaged_issue_names_whether_it_passed_or_each_reason_it_went_back() {
    let app = repo("acme/app");
    let triaged = |outcome, on_fail| {
        describe(&DaemonEvent::IssueTriaged { repo: &app, issue_id: &IssueId::GitHub(53), outcome, on_fail })
    };
    let failed = IssueTriageOutcome::NotReady(vec!["No acceptance criteria.".to_owned(), "Too broad".to_owned()]);

    assert_eq!(triaged(&IssueTriageOutcome::Ready, TriageOnFail::default()), "Issue triage passed acme/app#53.");
    for on_fail in [TriageOnFail::MoveAndComment, TriageOnFail::Move] {
        assert_eq!(
            triaged(&failed, on_fail),
            "Issue triage sent acme/app#53 back to the maintainer: No acceptance criteria.; Too broad."
        );
    }
    assert_eq!(
        triaged(&failed, TriageOnFail::Nothing),
        "Issue triage failed acme/app#53 and changed nothing on it: No acceptance criteria.; Too broad."
    );
    assert_eq!(
        triaged(&failed, TriageOnFail::Comment),
        "Issue triage held acme/app#53 where it is and commented: No acceptance criteria.; Too broad."
    );
}

#[test]
fn a_skipped_issue_names_who_marked_it_ready() {
    let skipped = describe(&DaemonEvent::IssueSkipped {
        repo: &repo("acme/green"),
        issue_id: &IssueId::GitHub(12),
        marked_ready_by: "mallory",
    });

    assert_eq!(skipped, "Skipped acme/green#12 because mallory, not the maintainer, moved it to ready.");
}

#[test]
fn a_reverted_stage_and_reapproval_notice_name_the_issue_actor_and_head() {
    let green = repo("acme/green");

    let reverted = describe(&DaemonEvent::IssueStageReverted {
        repo: &green,
        issue_id: &IssueId::GitHub(12),
        actor: "egregore-servitor[bot]",
        target: crate::ports::Stage::Triage,
    });
    let reapproval =
        describe(&DaemonEvent::ReapprovalNotified { repo: &green, pr_number: 44, new_head_sha: "abcdef1234567890" });

    assert_eq!(
        reverted,
        "Reverted acme/green#12 to triage because egregore-servitor[bot], not the maintainer, moved it to ready."
    );
    assert_eq!(
        reapproval,
        "Commented on acme/green pull request #44 that abcdef1 needs a fresh maintainer approval after branch update."
    );
}

#[test]
fn a_pause_names_the_failed_run_and_a_rate_limit_names_when_its_cooldown_ends() {
    let red = repo("acme/red");

    let paused = describe(&DaemonEvent::ProjectPaused { repo: &red, failed_run_url: "https://ci.example/runs/8" });
    let limited = describe(&DaemonEvent::HarnessRateLimited {
        harness: "claude",
        cooldown_ends_at: 1_800,
        reason: "429 Too Many Requests\n  retry later",
    });

    assert_eq!(
        paused,
        "Paused dispatch, merges, and branch updates in acme/red because its default branch CI failed in \
         https://ci.example/runs/8."
    );
    assert_eq!(limited, "Rate-limited claude until <1800>: 429 Too Many Requests retry later");
}

#[test]
fn an_aeon_pause_names_its_harness_when_known_and_the_reset_or_the_cooldown() {
    // Setup
    let pause = |harness: Option<&str>, resets_at| AeonPause {
        terminal: "t-aeon".to_owned(),
        harness: harness.map(str::to_owned),
        limit: UsageLimit { notice: "Usage limit reached".to_owned(), resets_at },
        rested_at: 100,
    };
    let pauses = [pause(Some("claude"), Some(1_800)), pause(Some("claude"), None), pause(None, Some(1_800))];

    // Execute
    let lines = pauses.map(|pause| {
        let event = DaemonEvent::AeonPausedAtUsageLimit { pause: &pause, cooldown_ends_at: 1_800 };
        (describe(&event), verb_and_tone(&event))
    });

    // Assert
    let limit = ("limit", LogTone::Plain);
    assert_eq!(
        lines,
        [
            ("Aeon in terminal t-aeon is paused at claude's usage limit until <1800>.".to_owned(), limit),
            (
                "Aeon in terminal t-aeon is paused at claude's usage limit and shows no reset time, so claude cools \
                 down until <1800>."
                    .to_owned(),
                limit
            ),
            (
                "Aeon in terminal t-aeon is paused at its usage limit until <1800>. Its harness is unknown, so none \
                 cools down."
                    .to_owned(),
                limit
            ),
        ]
    );
}

#[test]
fn a_polling_stop_names_when_agents_can_start_and_its_end_gets_its_own_line() {
    // Setup
    let events = [DaemonEvent::PollingStopped { until: 1_800 }, DaemonEvent::PollingRestarted];

    // Execute
    let lines = events.map(|event| (describe(&event), verb_and_tone(&event)));

    // Assert
    let limit = ("limit", LogTone::Plain);
    assert_eq!(
        lines,
        [
            (
                "Polling stopped, because every harness with slots is at its usage limit. No agents can start until \
                 <1800>."
                    .to_owned(),
                limit
            ),
            ("Polling started again after a usage limit.".to_owned(), limit),
        ]
    );
}

#[test]
fn a_usage_limit_pause_names_the_agent_its_harness_and_the_reset_or_the_cooldown() {
    let pause = |resets_at: Option<u64>| UsageLimitPause {
        agent: LabelledAgent {
            terminal: "t14j".to_owned(),
            repo: repo("acme/app"),
            harness: "claude".to_owned(),
            stage: AgentStage::Implement,
            work: Work::Issue("#171".to_owned()),
        },
        limit: UsageLimit { notice: "∷ Usage limit reached".to_owned(), resets_at },
        rested_at: 1_000,
    };
    let line = |pause: &UsageLimitPause, cooldown_ends_at: u64| {
        describe(&DaemonEvent::AgentPausedAtUsageLimit { pause, cooldown_ends_at })
    };

    assert_eq!(
        line(&pause(Some(7_000)), 7_000),
        "Agent in terminal t14j (implement, #171) is paused at claude's usage limit until <7000>."
    );
    assert_eq!(
        line(&pause(None), 2_800),
        "Agent in terminal t14j (implement, #171) is paused at claude's usage limit and shows no reset time, so \
         claude cools down until <2800>."
    );
}

#[test]
fn a_failed_call_names_the_project_the_call_and_the_error() {
    let green = repo("acme/green");
    let error = Error::Forge("502 Bad Gateway".to_owned());

    let for_project =
        describe(&DaemonEvent::CallFailed { repo: Some(&green), call: "list ready issues", error: &error });
    let for_daemon = describe(&DaemonEvent::CallFailed { repo: None, call: "list terminals", error: &error });

    assert_eq!(for_project, "list ready issues failed for acme/green: Code forge error: 502 Bad Gateway");
    assert_eq!(for_daemon, "list terminals failed: Code forge error: 502 Bad Gateway");
}

#[test]
fn a_reloaded_or_refused_manifest_names_its_project_and_file() {
    // Setup
    let green = repo("acme/green");
    let manifest = Path::new("/src/green/.agents/egregore.toml");
    let error = Error::Config("TOML parse error at line 3".to_owned());

    // Execute
    let reloaded = describe(&DaemonEvent::ManifestReloaded { repo: &green, manifest });
    let refused = describe(&DaemonEvent::ManifestRefused { repo: &green, manifest, error: &error });

    // Assert
    assert_eq!(reloaded, "Reloaded the manifest of acme/green from /src/green/.agents/egregore.toml.");
    assert_eq!(
        refused,
        "Kept the last valid manifest of acme/green, because /src/green/.agents/egregore.toml is not valid: \
         Configuration error: TOML parse error at line 3"
    );
}

#[test]
fn a_skipped_reconciler_or_source_failure_names_its_target_call_and_error() {
    let green = repo("acme/green");
    let error = Error::Forge("502 Bad Gateway".to_owned());

    let with_repo = describe(&DaemonEvent::ReconcilerSkipped {
        reconciler: "dispatch",
        repo: Some(&green),
        call: "claim issue",
        error: &error,
    });
    let without_repo = describe(&DaemonEvent::ReconcilerSkipped {
        reconciler: "dispatch",
        repo: None,
        call: "reconcile",
        error: &error,
    });
    let source = describe(&DaemonEvent::SourceFailed { repo: &green, call: "list open pull requests", error: "502" });

    assert_eq!(
        with_repo,
        "Skipping dispatch for acme/green this pass: claim issue failed: Code forge error: 502 Bad Gateway"
    );
    assert_eq!(without_repo, "Skipping dispatch this pass: reconcile failed: Code forge error: 502 Bad Gateway");
    assert_eq!(source, "Skipping acme/green (list open pull requests) this pass: 502");
}

#[test]
fn a_release_names_the_labels_it_removed_and_a_wait_names_its_reason() {
    let green = repo("acme/green");
    let removed = ["egregore:in-progress".to_owned()];
    let reason = WaitReason::OpenBlockers(vec!["#3".to_owned(), "acme/other#4".to_owned()]);

    let released =
        describe(&DaemonEvent::IssueReleased { repo: &green, issue_id: &IssueId::GitHub(5), removed: &removed });
    let waiting = describe(&DaemonEvent::IssueWaiting {
        repo: &green,
        issue_id: &IssueId::GitHub(6),
        title: "Add a flag",
        reason: &reason,
    });

    assert_eq!(released, "Released closed acme/green#5: removed egregore:in-progress.");
    assert_eq!(waiting, "Waiting: acme/green#6 \"Add a flag\": blocked by #3, acme/other#4.");
}

#[test]
fn a_wait_for_a_role_slot_names_each_skipped_entry_and_why() {
    // Setup
    let reason = WaitReason::NoFreeSlot {
        role: Role::Implementation,
        skipped: vec![
            SkippedEntry {
                entry: "pi/qwen".to_owned(),
                reason: HoldReason::RoleFull {
                    role: Role::Implementation,
                    entry: "pi/qwen".to_owned(),
                    slots: SlotUse { held: 0, planned: 1, limit: 1 },
                },
            },
            SkippedEntry {
                entry: "claude/sonnet".to_owned(),
                reason: HoldReason::HarnessCooling { harness: "claude".to_owned() },
            },
        ],
    };
    let green = repo("acme/green");

    // Execute
    let issue = describe(&DaemonEvent::IssueWaiting {
        repo: &green,
        issue_id: &IssueId::GitHub(6),
        title: "Add a flag",
        reason: &reason,
    });
    let launch =
        describe(&DaemonEvent::LaunchWaiting { repo: &green, work: "CI repair for pull request #9", reason: &reason });

    // Assert
    let skipped = "no free implementation slot: pi/qwen (0 of 1 held, 1 planned for another issue); claude/sonnet \
                   (claude is cooling down after a rate limit)";
    assert_eq!(issue, format!("Waiting: acme/green#6 \"Add a flag\": {skipped}."));
    assert_eq!(launch, format!("Waiting: CI repair for pull request #9 on acme/green: {skipped}."));
}

#[test]
fn a_held_message_names_its_terminal_what_it_is_about_and_why_it_waits() {
    let held = HeldMessage {
        terminal: "t13".to_owned(),
        about: "CI repair for pull request #145".to_owned(),
        reason: "no free claude slot (2 of 2 held)".to_owned(),
    };

    assert_eq!(
        describe(&DaemonEvent::MessageHeld { repo: &repo("acme/app"), held: &held }),
        "Held a message for terminal t13 on acme/app: CI repair for pull request #145, because no free claude slot \
         (2 of 2 held)."
    );
}

fn conflict() -> ConflictRepair {
    ConflictRepair {
        repo: repo("acme/app"),
        pr_number: 7,
        title: "Fix 7".to_owned(),
        head_sha: "sha-7".to_owned(),
        head_ref: "egregore/issue-11".to_owned(),
        default_branch: "main".to_owned(),
        default_tip: "tip-sha".to_owned(),
        attempt: 2,
        fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
    }
}

#[test]
fn a_merge_names_the_pull_request_its_head_the_method_and_why() {
    let app = repo("acme/app");

    let line = describe(&DaemonEvent::PullRequestMerged {
        repo: &app,
        pr_number: 7,
        head_sha: "abc123",
        method: MergeMethod::Squash,
        basis: crate::ports::MergeBasis::ReviewTriage,
        default_branch: "main",
    });

    assert_eq!(
        line,
        "Merged acme/app pull request #7 at abc123 by squash because review triage passed on a head built on the \
         tip of main."
    );
}

#[test]
fn a_merge_on_the_maintainers_approval_says_there_was_no_verdict() {
    // Setup
    let app = repo("acme/app");

    // Execute
    let line = describe(&DaemonEvent::PullRequestMerged {
        repo: &app,
        pr_number: 7,
        head_sha: "abc123",
        method: MergeMethod::Squash,
        basis: crate::ports::MergeBasis::MaintainerApproval,
        default_branch: "main",
    });

    // Assert
    assert_eq!(
        line,
        "Merged acme/app pull request #7 at abc123 by squash on the maintainer's approval, with no passing review \
         triage on a head built on the tip of main."
    );
}

#[test]
fn a_branch_update_names_the_tip_it_brought_in_and_why() {
    let app = repo("acme/app");

    let line = describe(&DaemonEvent::BranchUpdated {
        repo: &app,
        pr_number: 7,
        head_sha: "abc123",
        default_branch: "main",
        default_tip: "def456",
    });

    assert_eq!(
        line,
        "Brought main at def456 into acme/app pull request #7 at abc123 because the pull request fell behind it. \
         It merges once CI and review triage pass on its new head."
    );
}

#[test]
fn a_deferred_step_names_the_head_the_branch_moved_past_and_the_step() {
    let app = repo("acme/app");
    let deferred = |step| describe(&DaemonEvent::MergeDeferred { repo: &app, pr_number: 7, head_sha: "abc123", step });

    assert_eq!(
        deferred(QueueStep::Merge),
        "Left acme/app pull request #7 for the next pass because its branch moved past abc123 before the merge."
    );
    assert!(deferred(QueueStep::BranchUpdate).ends_with("before the branch update."));
}

#[test]
fn an_update_notice_names_the_terminal_the_pull_request_and_both_heads() {
    let notice = BranchUpdateNotice {
        repo: repo("acme/app"),
        forge: crate::config::ForgeKind::GitHub,
        pr_number: 7,
        head_ref: "egregore/issue-7".to_owned(),
        default_branch: "main".to_owned(),
        old_head_sha: "old".to_owned(),
        new_head_sha: "new".to_owned(),
    };

    let line = describe(&DaemonEvent::BranchUpdateMessaged { notice: &notice, terminal: "t7" });

    assert_eq!(line, "Told terminal t7 that main came into acme/app pull request #7, moving its head from old to new.");
}

#[test]
fn a_conflict_hand_over_names_the_pull_request_the_tip_and_the_attempt() {
    let (conflict, agent) = (conflict(), agent());

    let messaged = describe(&DaemonEvent::ConflictMessaged { conflict: &conflict, terminal: "t7" });
    let launched = describe(&DaemonEvent::ConflictLaunched { conflict: &conflict, agent: &agent });

    assert_eq!(messaged, "Told terminal t7 that acme/app pull request #7 conflicts with main at tip-sha (attempt 2).");
    assert_eq!(
        launched,
        "Launched an agent in terminal t42 (issue-11) with claude, model opus, effort high, on branch \
         egregore/issue-11 because acme/app pull request #7 conflicts with main at tip-sha (attempt 2)."
    );
}

#[test]
fn interface_lines_name_the_startup_step_and_the_warning() {
    // Setup
    let step = DaemonEvent::StartupStep { step: "ledger", outcome: "/l.db" };
    let warning = DaemonEvent::StartupWarning { warning: "no Resend key" };

    // Execute
    let lines = [describe(&step), describe(&warning)];

    // Assert
    assert_eq!(lines, ["Startup ledger: /l.db.", "Startup warning: no Resend key"]);
}

#[test]
fn an_unknown_agent_state_names_the_terminal_and_the_state() {
    let unknown = DaemonEvent::UnknownAgentState { address: "t7", state: "thinking" };

    let line = describe(&unknown);

    assert_eq!(
        line,
        "Herdr reports terminal t7 in state `thinking`, which egregore does not know, so it counts the terminal as not \
         busy."
    );
    assert_eq!(verb_and_tone(&unknown), ("warning", LogTone::Warning));
}
