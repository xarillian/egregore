use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::Path;

use egregore_contracts::{LogRecord, LogTone, StructuredLog};

use super::{CleanupReason, DaemonEvent, DaemonLog as _, LedgerLog, RefusedArchons, StructuredDaemonLog};
use crate::aeon_pause::AeonPause;
use crate::config::{MergeMethod, TriageOnFail};
use crate::daemon::comment_handover::{BranchWork, CommentBatch, SkipReason};
use crate::daemon::conflict_handover::ConflictRepair;
use crate::daemon::effect::{MessagePurpose, PullRequestEvent};
use crate::daemon::merge_queue::BranchUpdateNotice;
use crate::daemon::reconciler::WaitingRepair;
use crate::daemon::repair_fingerprint::RepairFingerprint;
use crate::daemon::roles::Role;
use crate::daemon::stall::{LabelledAgent, UsageLimitPause, Work};
use crate::daemon::world::testing::passed_pr;
use crate::daemon::world::{LabelChange, LabelSubject};
use crate::error::{Error, Result};
use crate::fingerprint::Fingerprint;
use crate::ports::StatusSource;
use crate::ports::{
    AgentObservation, AgentSession, AgentStage, Change, ChangeEntry, ClosedObservation, CommentKind, CommentTarget,
    FailedTriageRun, FinishedTerminal, ForgeComment, IssueId, IssueTransition, LabelChangeKind, Letter, MergeBasis,
    OpenPullRequest, PullRequestObservation, RecordedPullRequest, RepoId, SpecReviewOutcome, Stage, StallOutcome,
    StallRecord, StalledRun, StateStore, StatusVerdict, StepObservation, UsageLimit, UsageLimitObservation,
    WaitObservation,
};
use crate::text::one_line;
use crate::triage::IssueTriageOutcome;
use crate::triage::review_rules::SENT_BACK_TO_AGENT;

const ISSUE: IssueId = IssueId::GitHub(11);

fn app() -> RepoId {
    RepoId::parse("acme/app").expect("slug")
}

/// Words `event` with the runs of spaces that align its subject collapsed.
fn line(event: &DaemonEvent<'_>) -> String {
    one_line(&event.notice(&|secs| format!("<{secs}>")).line)
}

fn verb_and_tone(event: &DaemonEvent<'_>) -> (&'static str, LogTone) {
    let notice = event.notice(&|secs| secs.to_string());
    (notice.verb, notice.tone)
}

fn labels(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn comment(id: u64, target: CommentTarget) -> ForgeComment {
    ForgeComment {
        id,
        kind: CommentKind::Comment,
        target,
        author: "reader".to_owned(),
        author_can_write: true,
        body: "Please rebase.".to_owned(),
        url: format!("https://forge.example/c{id}"),
        created_at_epoch_secs: 100,
        location: None,
    }
}

fn verdict() -> StatusVerdict {
    StatusVerdict {
        state: "success".to_owned(),
        description: "May merge".to_owned(),
        source: StatusSource::Forge(None),
    }
}

#[test]
fn a_pass_start_names_each_project_it_polls() {
    // Setup
    let projects = [RepoId::parse("acme/green").expect("slug"), RepoId::parse("acme/red").expect("slug")];

    // Execute
    let polling = line(&DaemonEvent::PassStarted { projects: &projects });
    let idle = line(&DaemonEvent::PassStarted { projects: &[] });

    // Assert
    assert_eq!(polling, "Pass started, polling acme/green, acme/red.");
    assert_eq!(idle, "Pass started with no projects to poll.");
}

#[test]
fn a_role_without_context_names_the_project_the_role_and_the_silencing_key() {
    // Setup
    let app = app();

    // Execute
    let in_project = line(&DaemonEvent::RoleWithoutContext { repo: Some(&app), role: &Role::Implementation });
    let outside = line(&DaemonEvent::RoleWithoutContext { repo: None, role: &Role::Aeon });

    // Assert
    assert_eq!(
        in_project,
        "implementation agents in acme/app get only the baseline: neither the machine config nor \
         .agents/egregore.toml has [agents.implementation]. Set no_context = true in either to silence this."
    );
    assert_eq!(
        outside,
        "The aeon gets only the baseline: no project holds the daemon's directory. Add [agents.aeon] to the machine \
         config."
    );
}

#[test]
fn issue_events_name_the_issue_its_new_stage_and_why() {
    // Setup
    let app = app();
    let swapped = IssueTransition::Labels { removed: labels(&["triage"]), added: labels(&["in-progress"]) };
    let cleared = IssueTransition::Labels { removed: labels(&["in-progress"]), added: Vec::new() };
    let moved = IssueTransition::State { to: "Todo".to_owned() };
    let not_ready = IssueTriageOutcome::NotReady(labels(&["has 1 entry under Open", "names no file"]));
    let triaged = |on_fail| DaemonEvent::IssueTriaged { repo: &app, issue_id: &ISSUE, outcome: &not_ready, on_fail };
    let asked = |reasons: &[&str]| IssueTriageOutcome::Asked { thread: "thr-7".to_owned(), reasons: labels(reasons) };
    let outside = IssueTriageOutcome::OutsideTriageStage("has status `In progress`, not `Todo`".to_owned());
    let on_fail = TriageOnFail::Comment;
    let repo = &app;
    let issue_id = &ISSUE;

    // Execute
    let lines = [
        DaemonEvent::IssueClaimed { repo, issue_id, transition: &swapped },
        DaemonEvent::IssueClaimed { repo, issue_id, transition: &cleared },
        DaemonEvent::IssueMoved {
            repo,
            issue_id,
            pr_number: 9,
            cause: PullRequestEvent::ClosedUnmerged,
            transition: &moved,
        },
        DaemonEvent::IssueMoved { repo, issue_id, pr_number: 9, cause: PullRequestEvent::Reopened, transition: &moved },
        DaemonEvent::IssueMoved {
            repo,
            issue_id,
            pr_number: 9,
            cause: PullRequestEvent::AwaitsReview,
            transition: &moved,
        },
        DaemonEvent::IssueOffered { repo, issue_id, transition: &moved },
        DaemonEvent::IssueReleased { repo, issue_id, removed: &labels(&["in-progress"]) },
        DaemonEvent::IssueStageReverted { repo, issue_id, actor: "bot", target: Stage::Triage },
        DaemonEvent::IssueSkipped { repo, issue_id, marked_ready_by: "bot" },
        DaemonEvent::IssueTriaged { repo, issue_id, outcome: &IssueTriageOutcome::Ready, on_fail },
        triaged(TriageOnFail::Move),
        triaged(on_fail),
        triaged(TriageOnFail::Nothing),
        DaemonEvent::IssueTriaged { repo, issue_id, outcome: &asked(&["scope: 0.60"]), on_fail },
        DaemonEvent::IssueTriaged { repo, issue_id, outcome: &asked(&[]), on_fail },
        DaemonEvent::IssueTriaged { repo, issue_id, outcome: &outside, on_fail },
        DaemonEvent::IssueUnlisted { repo, issue: "#11" },
        DaemonEvent::IssueResolved { repo, issue_id, episode: 2 },
        DaemonEvent::SpecSubmitted { repo, issue_id, episode: 2, commit: "abc" },
        DaemonEvent::SpecBlocked { repo, issue_id, reason: "no such table" },
    ]
    .map(|event| line(&event));

    // Assert
    assert_eq!(
        lines,
        [
            "#11 stage: in-progress [app]",
            "#11 stage: removed in-progress [app]",
            "#11 stage: Todo (PR 9 closed without merging) [app]",
            "#11 stage: Todo (PR 9 reopened) [app]",
            "#11 stage: Todo (PR 9 waits for review) [app]",
            "#11 stage: Todo (the operator added it) [app]",
            "#11 stage: released (removed in-progress) [app]",
            "#11 stage: triage (bot is not the maintainer) [app]",
            "pick up #11 fault: bot, not the maintainer, moved it to ready [app]",
            "#11 issue triage: ready [app]",
            "#11 issue triage: sent back (has 1 entry under Open; names no file) [app]",
            "#11 issue triage: not ready, commented (has 1 entry under Open; names no file) [app]",
            "#11 issue triage: not ready, left alone (has 1 entry under Open; names no file) [app]",
            "#11 issue triage: asked the operator in thr-7 (scope: 0.60) [app]",
            "#11 issue triage: asked the operator in thr-7 [app]",
            "#11 issue triage: not judged (has status `In progress`, not `Todo`) [app]",
            "#11 listing: no longer listed [app]",
            "#11 stage: already solved [app]",
            "#11 spec: submitted (claim episode 2, against abc) [app]",
            "#11 spec: sent back (no such table) [app]",
        ]
    );
}

#[test]
fn a_label_change_names_its_subject_and_the_actor_when_the_forge_reports_one() {
    // Setup
    let app = app();
    let changed = |subject, change, actor: Option<&str>| {
        let change = LabelChange { subject, label: "p1".to_owned(), change, actor: actor.map(str::to_owned) };
        line(&DaemonEvent::LabelChanged { repo: &app, change: &change })
    };

    // Execute
    let on_issue = changed(LabelSubject::Issue(ISSUE), LabelChangeKind::Removed, Some("reader"));
    let on_pull_request = changed(LabelSubject::PullRequest(9), LabelChangeKind::Added, None);

    // Assert
    assert_eq!(on_issue, "#11 label: p1 removed (by reader) [app]");
    assert_eq!(on_pull_request, "PR 9 label: p1 added [app]");
}

#[test]
fn a_hand_over_names_the_pull_request_the_agent_and_what_it_was_told() {
    // Setup
    let app = app();
    let repo = &app;
    let verdict = verdict();
    let notice = BranchUpdateNotice {
        repo: app.clone(),
        forge: crate::config::ForgeKind::GitHub,
        pr_number: 7,
        head_ref: "egregore/issue-7".to_owned(),
        default_branch: "main".to_owned(),
        old_head_sha: "old".to_owned(),
        new_head_sha: "new".to_owned(),
    };
    let conflict = ConflictRepair {
        repo: app.clone(),
        pr_number: 7,
        title: "Fix 7".to_owned(),
        head_sha: "sha-7".to_owned(),
        head_ref: "egregore/issue-11".to_owned(),
        default_branch: "main".to_owned(),
        default_tip: "tip".to_owned(),
        checkout: None,
        attempt: 2,
        fingerprint: RepairFingerprint::Stored(Fingerprint::parse("tst-abc123").expect("fingerprint")),
        issue: None,
    };
    let batch = |work| CommentBatch {
        repo: app.clone(),
        branch: "egregore/issue-11".to_owned(),
        work,
        title: String::new(),
        comments: vec![comment(1, CommentTarget::PullRequest(7)), comment(2, CommentTarget::Issue(11))],
        fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
    };
    let on_both = batch(BranchWork::Issue { issue: ISSUE, pull_request: Some(7) });
    let on_issue = batch(BranchWork::Issue { issue: ISSUE, pull_request: None });
    let (pr_number, terminal) = (7, "t7");
    let failed =
        |failed_run_url| DaemonEvent::RepairMessaged { repo, pr_number, terminal, workflow_name: "CI", failed_run_url };
    let purpose = MessagePurpose::Conflict(Box::new(conflict.clone()));
    let archon = "herald";

    // Execute
    let lines = [
        failed("https://ci.example/1"),
        failed(""),
        DaemonEvent::VerdictHandedOver { repo, pr_number, terminal, verdict: &verdict },
        DaemonEvent::SendBackHandedOver { repo, pr_number, terminal },
        DaemonEvent::StackedBaseMessaged { repo, pr_number, underneath: 5, terminal, merged: Some("abc") },
        DaemonEvent::StackedBaseMessaged { repo, pr_number, underneath: 5, terminal, merged: None },
        DaemonEvent::BranchUpdateMessaged { notice: &notice, terminal },
        DaemonEvent::ConflictMessaged { conflict: &conflict, terminal },
        DaemonEvent::CommentsMessaged { batch: &on_both, terminal },
        DaemonEvent::CommentsMessaged { batch: &on_issue, terminal },
        DaemonEvent::ArchonMailed { archon, pr_number, purpose: &purpose },
        DaemonEvent::ArchonSandboxReplaced { conflict: &conflict, archon, paths: &["new.toml".to_owned()] },
    ]
    .map(|event| line(&event));

    // Assert
    assert_eq!(
        lines,
        [
            "PR 7 told: terminal t7 (CI failed in https://ci.example/1) [app]",
            "PR 7 told: terminal t7 (CI failed) [app]",
            "PR 7 told: terminal t7 (review triage is success: May merge) [app]",
            "PR 7 told: terminal t7 (the operator sent it back) [app]",
            "PR 7 told: terminal t7 (PR 5 underneath merged as abc) [app]",
            "PR 7 told: terminal t7 (PR 5 underneath closed without merging) [app]",
            "PR 7 told: terminal t7 (main came in at new) [app]",
            "PR 7 told: terminal t7 (conflicts with main at tip, attempt 2) [app]",
            "PR 7 told: terminal t7 (https://forge.example/c1, https://forge.example/c2) [app]",
            "#11 told: terminal t7 (https://forge.example/c1, https://forge.example/c2) [app]",
            "PR 7 told: archon herald (the conflict of pull request #7 with main) [app]",
            "PR 7 agent: closed the terminal of archon herald (its sandbox does not mount new.toml read-only) [app]",
        ]
    );
}

#[test]
fn a_skipped_comment_names_its_link_and_why() {
    // Setup
    let app = app();
    let skipped = |target, reason| {
        let comment = comment(3, target);
        line(&DaemonEvent::CommentSkipped { repo: &app, comment: &comment, reason })
    };

    // Execute
    let reader = skipped(CommentTarget::PullRequest(7), SkipReason::NoWriteAccess);
    let own = skipped(CommentTarget::Issue(11), SkipReason::OwnComment);
    let foreign = skipped(CommentTarget::Issue(11), SkipReason::NotFactoryWork);

    // Assert
    assert_eq!(reader, "PR 7 comment: skipped (reader lacks write access, https://forge.example/c3) [app]");
    assert_eq!(own, "#11 comment: skipped (the agent's own comment, https://forge.example/c3) [app]");
    assert_eq!(foreign, "#11 comment: skipped (not the factory's work, https://forge.example/c3) [app]");
}

#[test]
fn a_pull_request_event_names_what_the_daemon_did_to_it_and_why() {
    // Setup
    let app = app();
    let (repo, pr_number, head_sha, default_branch) = (&app, 7, "abc", "main");
    let merged = |basis| DaemonEvent::PullRequestMerged {
        repo,
        pr_number,
        head_sha,
        method: MergeMethod::Squash,
        basis,
        default_branch,
    };

    // Execute
    let lines = [
        merged(MergeBasis::ReviewTriage),
        merged(MergeBasis::MaintainerApproval),
        DaemonEvent::BranchUpdated { repo, pr_number, head_sha, default_branch, default_tip: "tip" },
        DaemonEvent::ReapprovalNotified { repo, pr_number, new_head_sha: "abc" },
        DaemonEvent::PullRequestBaseChanged { repo, pr_number, underneath: 5, from: "egregore/issue-5", to: "main" },
        DaemonEvent::ProjectPaused { repo, failed_run_url: "https://ci.example/7" },
        DaemonEvent::WorktreeRemoved { repo, branch: "egregore/issue-11", reason: CleanupReason::PullRequestMerged },
    ]
    .map(|event| line(&event));

    // Assert
    assert_eq!(
        lines,
        [
            "PR 7 merge: squash (review triage passed) [app]",
            "PR 7 merge: squash (the maintainer approved) [app]",
            "PR 7 branch: brought main in at tip [app]",
            "PR 7 approval: needed again (the branch was updated) [app]",
            "PR 7 base: main (PR 5 merged) [app]",
            "dispatch state: paused (default branch CI failed in https://ci.example/7) [app]",
            "egregore/issue-11 worktree: removed (merged) [app]",
        ]
    );
}

#[test]
fn a_failed_triage_run_names_its_error_its_link_and_the_status_it_left() {
    // Setup
    let app = app();
    let pr = OpenPullRequest { title: String::new(), ..passed_pr(151, "egregore/issue-150") };
    let run = FailedTriageRun {
        id: 5,
        url: "https://ci.example/5".to_owned(),
        head_sha: "sha-151".to_owned(),
        event: "workflow_run".to_owned(),
        display_title: String::new(),
        pull_requests: Vec::new(),
        created_at_epoch_secs: 1_700,
    };
    let verdict = verdict();
    let failed =
        |error, verdict| line(&DaemonEvent::TriageRunFailed { repo: &app, run: &run, pr: &pr, error, verdict });

    // Execute
    let bare = failed(None, None);
    let full = failed(Some("Error: too large.\n  Split it."), Some(&verdict));

    // Assert
    assert_eq!(bare, "PR 151 review triage run: failed (https://ci.example/5) [app]");
    assert_eq!(
        full,
        "PR 151 review triage run: failed (Error: too large. Split it., https://ci.example/5, though its status is \
         success: May merge) [app]"
    );
}

#[test]
fn an_aeon_pause_names_its_harness_when_known_and_when_it_ends() {
    // Setup
    let pause = |harness: Option<&str>| AeonPause {
        terminal: "t-aeon".to_owned(),
        harness: harness.map(str::to_owned),
        limit: UsageLimit { notice: "Usage limit reached".to_owned(), resets_at: Some(1_800) },
        rested_at: 100,
    };

    // Execute
    let lines = [pause(Some("claude")), pause(None)]
        .map(|pause| line(&DaemonEvent::AeonPausedAtUsageLimit { pause: &pause, cooldown_ends_at: 1_800 }));

    // Assert
    assert_eq!(
        lines,
        [
            "aeon watch: paused (claude usage limit, until <1800>)",
            "aeon watch: paused (usage limit, until <1800>, on an unknown harness, so none cools down)",
        ]
    );
}

#[test]
fn an_ended_cooldown_names_its_harness_and_the_operator() {
    // Setup
    let event = DaemonEvent::CooldownEnded { harness: "claude" };

    // Execute
    let logged = line(&event);

    // Assert
    assert_eq!(logged, "claude cooldown: ended (by the operator)");
}

#[test]
fn a_polling_stop_names_when_agents_can_start_and_its_end_gets_its_own_line() {
    // Setup
    let events = [DaemonEvent::PollingStopped { until: 1_800 }, DaemonEvent::PollingRestarted];

    // Execute
    let lines = events.map(|event| (line(&event), verb_and_tone(&event)));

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
fn each_usage_limit_a_harness_reports_is_stored_with_only_the_reset_time_it_gave() {
    // Setup
    let aeon = |harness: Option<&str>| AeonPause {
        terminal: "t-aeon".to_owned(),
        harness: harness.map(str::to_owned),
        limit: UsageLimit { notice: "Usage limit reached".to_owned(), resets_at: Some(1_800) },
        rested_at: 100,
    };
    let (known, unknown) = (aeon(Some("claude")), aeon(None));
    let events = [
        DaemonEvent::AeonPausedAtUsageLimit { pause: &known, cooldown_ends_at: 1_800 },
        DaemonEvent::AeonPausedAtUsageLimit { pause: &unknown, cooldown_ends_at: 1_800 },
        DaemonEvent::HarnessRateLimited { harness: "pi", cooldown_ends_at: 7, reason: "no" },
        DaemonEvent::AeonModelRateLimited { harness: "codex", model: "fable", cooldown_ends_at: 7, reason: "429" },
    ];
    let (ledger, records) = (Ledger::default(), Records::default());
    let daemon_log = StructuredDaemonLog::new(&records);

    // Execute
    events.iter().try_for_each(|event| LedgerLog::new(&ledger, &daemon_log, 100).record(event)).expect("record");

    // Assert
    let stored = |harness: &str, resets_at| UsageLimitObservation { harness: harness.to_owned(), resets_at };
    assert_eq!(*ledger.limits.borrow(), [stored("claude", Some(1_800)), stored("pi", None), stored("codex", None)]);
}

#[test]
fn a_limit_names_when_it_ends() {
    // Setup
    let pause = UsageLimitPause {
        agent: LabelledAgent {
            terminal: "t14j".to_owned(),
            repo: app(),
            harness: "claude".to_owned(),
            stage: AgentStage::Implement,
            work: Work::Issue("#171".to_owned()),
        },
        limit: UsageLimit { notice: "Usage limit reached".to_owned(), resets_at: Some(7_000) },
        rested_at: 1_000,
    };

    // Execute
    let agent = line(&DaemonEvent::AgentPausedAtUsageLimit { pause: &pause, cooldown_ends_at: 7_000 });
    let harness = line(&DaemonEvent::HarnessRateLimited { harness: "claude", cooldown_ends_at: 7, reason: "429" });
    let model = line(&DaemonEvent::AeonModelRateLimited {
        harness: "claude",
        model: "fable",
        cooldown_ends_at: 7,
        reason: "429",
    });

    // Assert
    assert_eq!(agent, "#171 watch: paused (claude usage limit, until <7000>) [app]");
    assert_eq!(harness, "claude rate limit: until <7> (429)");
    assert_eq!(model, "aeon claude/fable rate limit: until <7> (429)");
}

#[test]
fn a_waiting_repair_names_the_pull_request_its_start_and_since_when_the_workflow_fails() {
    // Setup
    let repair = WaitingRepair {
        repo: app(),
        pr_number: 7,
        head_sha: "sha-7".to_owned(),
        workflow_name: "Mutation testing".to_owned(),
        failing_since_epoch_secs: 100,
        starts_at: 1_300,
    };

    // Execute
    let waiting = line(&DaemonEvent::RepairWaiting { repair: &repair });

    // Assert
    assert_eq!(waiting, "PR 7 CI repair: waits until <1300> (Mutation testing failing since <100>) [app]");
}

#[test]
fn a_failure_names_the_call_and_its_error_on_one_line() {
    // Setup
    let app = app();
    let error = Error::Forge("502\n  try again".to_owned());

    // Execute
    let lines = [
        DaemonEvent::CallFailed { repo: Some(&app), call: "list issues", error: &error },
        DaemonEvent::CallFailed { repo: None, call: "list terminals", error: &error },
        DaemonEvent::ReconcilerSkipped { reconciler: "dispatch", repo: Some(&app), call: "claim", error: &error },
        DaemonEvent::SourceFailed { repo: &app, call: "list pull requests", error: "502" },
        DaemonEvent::AeonUnavailable { reason: "no slot" },
        DaemonEvent::WorktreeTeardownFailed { worktree: Path::new("/work/11"), error: &error },
    ]
    .map(|event| line(&event));

    // Assert
    assert_eq!(
        lines,
        [
            "list issues fault: Code forge error: 502 try again [app]",
            "list terminals fault: Code forge error: 502 try again",
            "dispatch: claim fault: Code forge error: 502 try again [app]",
            "list pull requests fault: 502 [app]",
            "launch aeon fault: no slot",
            "tear down /work/11 fault: Code forge error: 502 try again",
        ]
    );
}

#[test]
fn board_news_names_its_subject_and_who_heard_it() {
    // Setup
    let app = app();
    let letter = Letter {
        id: "q-3 answer".to_owned(),
        subject: "q-3".to_owned(),
        about: "the answer from aeon".to_owned(),
        text: "Forks.".to_owned(),
        addressees: BTreeSet::new(),
    };

    // Execute
    let servitor = line(&DaemonEvent::LetterDelivered { repo: Some(&app), terminal: "t14", letter: &letter });
    let aeon = line(&DaemonEvent::LetterDelivered { repo: None, terminal: "t2", letter: &letter });

    // Assert
    assert_eq!(servitor, "q-3 told: terminal t14 (the answer from aeon) [app]");
    assert_eq!(aeon, "q-3 told: aeon (the answer from aeon)");
}

#[test]
fn a_reloaded_or_refused_manifest_names_its_project_and_file() {
    // Setup
    let app = app();
    let manifest = Path::new("/work/.agents/egregore.toml");
    let error = Error::Config("line 1\nunclosed table".to_owned());

    // Execute
    let reloaded = line(&DaemonEvent::ManifestReloaded { repo: &app, manifest });
    let refused = line(&DaemonEvent::ManifestRefused { repo: &app, manifest, error: &error });

    // Assert
    assert_eq!(reloaded, "Reloaded the manifest of acme/app from /work/.agents/egregore.toml.");
    assert_eq!(
        refused,
        "Kept the last valid manifest of acme/app, because /work/.agents/egregore.toml is not valid: Configuration \
         error: line 1 unclosed table"
    );
}

#[test]
fn a_reloaded_or_refused_machine_config_names_its_file() {
    // Setup
    let config = Path::new("/home/me/.config/egregore/config.toml");
    let error = Error::Config("TOML parse error at line 3".to_owned());
    let reloaded = DaemonEvent::MachineConfigReloaded { config };
    let refused = DaemonEvent::MachineConfigRefused { config, error: &error };
    let warned = DaemonEvent::MachineConfigWarning { warning: "TYPESAFE_API_KEY is not set" };

    // Execute
    let sentences = [line(&reloaded), line(&refused), line(&warned)];
    let looks = [verb_and_tone(&reloaded), verb_and_tone(&refused), verb_and_tone(&warned)];

    // Assert
    assert_eq!(
        sentences,
        [
            "Reloaded the machine config from /home/me/.config/egregore/config.toml.",
            "Kept the last valid machine config, because /home/me/.config/egregore/config.toml cannot be applied: \
             Configuration error: TOML parse error at line 3",
            "The reloaded machine config needs attention: TYPESAFE_API_KEY is not set"
        ]
    );
    assert_eq!(looks, [("config", LogTone::Plain), ("config", LogTone::Warning), ("warning", LogTone::Warning)]);
}

#[test]
fn a_key_change_says_what_came_of_it_and_only_a_problem_is_a_warning() {
    // Setup
    let app = app();
    let error = Error::Config("line 2 is not NAME=value".to_owned());
    let events = [
        DaemonEvent::KeysReloaded,
        DaemonEvent::KeysRefused { error: &error },
        DaemonEvent::ProjectWaits { warning: "Agents cannot work on acme/app: FORGEJO_TOKEN is not set" },
        DaemonEvent::ProjectConnected { repo: &app },
    ];

    // Execute
    let sentences = events.each_ref().map(line);
    let looks = events.each_ref().map(verb_and_tone);

    // Assert
    assert_eq!(
        sentences,
        [
            "Reloaded the keys.",
            "Kept the keys in force, because the changed ones do not work: Configuration error: line 2 is not \
             NAME=value",
            "Agents cannot work on acme/app: FORGEJO_TOKEN is not set",
            "Connected acme/app, which waited for a key.",
        ]
    );
    let (plain, warning) = (("config", LogTone::Plain), LogTone::Warning);
    assert_eq!(looks, [plain, ("config", warning), ("warning", warning), plain]);
}

#[test]
fn a_change_to_a_projects_archons_names_the_project_and_what_became_of_them() {
    // Setup
    let error = Error::Config("/work/app/.agents/archons/docs.toml: unknown field `moddel`".to_owned());
    let reloaded =
        DaemonEvent::ProjectArchonsReloaded { repo: "acme/app", folder: Path::new("/work/app/.agents/archons") };
    let refused = |archons| DaemonEvent::ProjectArchonsRefused { repo: "acme/app", error: &error, archons };
    let events = [
        reloaded,
        refused(RefusedArchons::Kept),
        refused(RefusedArchons::Stopped),
        refused(RefusedArchons::NotStarted),
    ];

    // Execute
    let sentences = events.each_ref().map(line);
    let tones = events.each_ref().map(|event| verb_and_tone(event).1);

    // Assert
    let reason = "Configuration error: /work/app/.agents/archons/docs.toml: unknown field `moddel`";
    assert_eq!(
        sentences,
        [
            "Reloaded the archons of acme/app from /work/app/.agents/archons.".to_owned(),
            format!("Kept the last valid archons of acme/app, because {reason}"),
            format!("Stopped the archons of acme/app, because {reason}"),
            format!("Started no archon of acme/app, because {reason}"),
        ]
    );
    assert_eq!(tones, [LogTone::Plain, LogTone::Warning, LogTone::Warning, LogTone::Warning]);
}

#[test]
fn a_failure_or_startup_warning_is_drawn_as_a_warning_and_a_change_is_not() {
    // Setup
    let app = app();
    let error = Error::Forge("502".to_owned());

    // Execute
    let failed = verb_and_tone(&DaemonEvent::CallFailed { repo: None, call: "list terminals", error: &error });
    let warned = verb_and_tone(&DaemonEvent::StartupWarning { warning: "no bwrap" });
    let changed = verb_and_tone(&DaemonEvent::IssueUnlisted { repo: &app, issue: "#11" });

    // Assert
    assert_eq!(failed, ("fault", LogTone::Warning));
    assert_eq!(warned, ("warning", LogTone::Warning));
    assert_eq!(changed, ("changed", LogTone::Plain));
}

#[test]
fn a_spec_review_reads_as_its_outcome_and_the_reason_given() {
    // Setup
    let app = app();
    let reviewed =
        |outcome, reason| DaemonEvent::SpecReviewed { repo: &app, issue_id: &ISSUE, episode: 0, outcome, reason };

    // Execute
    let lines = [
        line(&reviewed(SpecReviewOutcome::Approved, None)),
        line(&reviewed(SpecReviewOutcome::Revised, None)),
        line(&reviewed(SpecReviewOutcome::Denied, Some("No tests."))),
    ];

    // Assert
    assert_eq!(
        lines,
        [
            "#11 spec review: approved [app]",
            "#11 spec review: revised [app]",
            "#11 spec review: denied (No tests.) [app]",
        ]
    );
}

#[test]
fn a_change_that_review_triage_sends_back_to_its_agent_does_not_read_as_held() {
    // Setup
    let app = app();
    let judged = |state: &str, description: &str| {
        let verdict = StatusVerdict {
            state: state.to_owned(),
            description: description.to_owned(),
            source: StatusSource::Ledger,
        };
        line(&DaemonEvent::ReviewJudged { repo: &app, pr_number: 9, verdict: &verdict })
    };

    // Execute
    let lines = [
        judged("success", "May merge"),
        judged("failure", &format!("{SENT_BACK_TO_AGENT}: comments")),
        judged("failure", "Requires maintainer review: Classifier held diff"),
    ];

    // Assert
    assert_eq!(
        lines,
        [
            "PR 9 review triage: passed (May merge) [app]",
            "PR 9 review triage: sent back (Sent back to the agent: comments) [app]",
            "PR 9 review triage: held (Requires maintainer review: Classifier held diff) [app]",
        ]
    );
}

/// A ledger that names one agent, and keeps changes and usage limits unless it is broken.
#[derive(Default)]
struct Ledger {
    broken: bool,
    changes: RefCell<Vec<Change>>,
    limits: RefCell<Vec<UsageLimitObservation>>,
}

impl Ledger {
    fn keep(&self, entry: ChangeEntry, at: u64) -> Result<Change> {
        if self.broken {
            return Err(Error::Database("disk full".to_owned()));
        }
        let change = Change { id: 1, at, entry };
        self.changes.borrow_mut().push(change.clone());
        Ok(change)
    }
}

impl StateStore for Ledger {
    fn run_session(&self, _: &str) -> Result<Option<AgentSession>> {
        Ok(None)
    }

    fn record_run_model(&self, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }

    fn record_stall(&self, _: &str, _: &StallRecord, _: u64) -> Result<()> {
        Ok(())
    }

    fn open_stalls(&self) -> Result<Vec<StalledRun>> {
        Ok(Vec::new())
    }

    fn record_resume_timeout(&self, _: u64) -> Result<()> {
        Ok(())
    }

    fn record_resume_failure(&self, _: u64, _: &str) -> Result<()> {
        Ok(())
    }

    fn record_stall_question(&self, _: u64, _: &str) -> Result<()> {
        Ok(())
    }

    fn record_sent_back(&self, _: u64) -> Result<()> {
        Ok(())
    }

    fn end_stall(&self, _: u64, _: StallOutcome, _: u64) -> Result<()> {
        Ok(())
    }

    fn observe_agents(
        &self,
        _agents: &[AgentObservation],
        _finished: &[FinishedTerminal],
        _at: u64,
    ) -> Result<Vec<Change>> {
        Ok(Vec::new())
    }

    fn open_run_terminals(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn observe_steps(&self, _repo: &RepoId, _steps: &[StepObservation], _at: u64) -> Result<()> {
        Ok(())
    }

    fn record_usage_limit(&self, limit: &UsageLimitObservation, _at: u64) -> Result<()> {
        self.limits.borrow_mut().push(limit.clone());
        Ok(())
    }

    fn record_run_start(&self, agent: &AgentObservation, _at: u64) -> Result<Change> {
        Err(Error::Database(format!("no run starts here: {agent:?}")))
    }

    fn end_run(&self, _terminal: &str, _outcome: &str, _at: u64) -> Result<Option<Change>> {
        Ok(None)
    }

    fn observe_pull_requests(
        &self,
        _repo: &RepoId,
        _open: &[PullRequestObservation],
        _closed: &[ClosedObservation],
        _at: u64,
    ) -> Result<Vec<Change>> {
        Ok(Vec::new())
    }

    fn observe_issues(&self, _repo: &RepoId, _source: &str, _issues: &[crate::ports::TrackedIssue]) -> Result<()> {
        Ok(())
    }

    fn issues_read_until(&self, _repo: &RepoId, _source: &str) -> Result<Option<u64>> {
        Ok(None)
    }

    fn recorded_open_pull_requests(&self, _repo: &RepoId) -> Result<Vec<RecordedPullRequest>> {
        Ok(Vec::new())
    }

    fn observe_waits(&self, _repo: &RepoId, _waits: &[WaitObservation], _at: u64) -> Result<Vec<Change>> {
        Ok(Vec::new())
    }

    fn waits(&self, _repo: &RepoId) -> Result<Vec<WaitObservation>> {
        Ok(Vec::new())
    }

    /// Records a fault with an error it has not seen, as one change.
    fn record_fault(&self, repo: Option<&RepoId>, call: &str, error: &str, at: u64) -> Result<Option<Change>> {
        if self.changes.borrow().iter().any(|change| change.entry.new.as_deref() == Some(error)) {
            return Ok(None);
        }
        let entry = ChangeEntry {
            repo: repo.cloned(),
            subject: call.to_owned(),
            field: "fault".to_owned(),
            old: None,
            new: Some(error.to_owned()),
            reason: None,
        };
        self.keep(entry, at).map(Some)
    }

    fn clear_faults(&self, _since: u64, _at: u64) -> Result<Vec<Change>> {
        Ok(Vec::new())
    }

    fn agent_in(&self, terminal: &str) -> Result<Option<String>> {
        Ok((terminal == "t14").then(|| "#42/ldthmrgp".to_owned()))
    }

    fn record_change(&self, entry: &ChangeEntry, at: u64) -> Result<Change> {
        self.keep(entry.clone(), at)
    }

    fn changes_after(&self, _id: u64) -> Result<Vec<Change>> {
        Ok(self.changes.borrow().clone())
    }
}

/// Keeps each record it is given.
#[derive(Default)]
struct Records(RefCell<Vec<LogRecord>>);

impl StructuredLog for Records {
    fn emit(&self, record: &LogRecord) -> Result<()> {
        self.0.borrow_mut().push(record.clone());
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        format!("<{epoch_secs}>")
    }

    fn path(&self) -> Option<&Path> {
        None
    }
}

impl Records {
    fn lines(&self) -> Vec<(String, String)> {
        self.0.borrow().iter().map(|record| (record.verb.clone(), one_line(&record.text))).collect()
    }
}

#[test]
fn the_log_prints_the_change_the_ledger_committed_under_the_agents_own_name() -> Result<()> {
    // Setup
    let (ledger, records) = (Ledger::default(), Records::default());
    let file_log = StructuredDaemonLog::new(&records);
    let log = LedgerLog::new(&ledger, &file_log, 700);
    let app = app();
    let news = Letter {
        id: "q-3 answer".to_owned(),
        subject: "q-3".to_owned(),
        about: "the answer from aeon".to_owned(),
        text: "Forks.".to_owned(),
        addressees: BTreeSet::new(),
    };

    // Execute
    for terminal in ["t14", "t15"] {
        log.record(&DaemonEvent::LetterDelivered { repo: Some(&app), terminal, letter: &news })?;
    }

    // Assert
    let told = |agent: &str| ("changed".to_owned(), format!("q-3 told: {agent} (the answer from aeon) [app]"));
    assert_eq!(records.lines(), [told("#42/ldthmrgp"), told("terminal t15")]);
    assert_eq!(ledger.changes_after(0)?.iter().map(|change| change.at).collect::<Vec<_>>(), [700, 700]);
    assert_eq!(log.local_time(5), "<5>");
    Ok(())
}

#[test]
fn a_fault_is_a_warning_once_and_still_printed_when_the_ledger_cannot_keep_it() -> Result<()> {
    // Setup
    let (working, broken) = (Ledger::default(), Ledger { broken: true, ..Ledger::default() });
    let (kept, unkept) = (Records::default(), Records::default());
    let error = Error::Forge("502".to_owned());
    let failed = DaemonEvent::CallFailed { repo: None, call: "list terminals", error: &error };

    // Execute
    for (ledger, records) in [(&working, &kept), (&broken, &unkept)] {
        let file_log = StructuredDaemonLog::new(records);
        let log = LedgerLog::new(ledger, &file_log, 700);
        log.record(&failed)?;
        log.record(&failed)?;
    }

    // Assert
    let verbs = |records: &Records| records.lines().into_iter().map(|(verb, _)| verb).collect::<Vec<_>>();
    assert_eq!(verbs(&kept), ["fault"], "the same error is one change");
    assert_eq!(verbs(&unkept), ["fault", "fault"]);
    Ok(())
}

#[test]
fn a_fault_that_ended_is_a_plain_change() {
    // Setup
    let ended = Change {
        id: 1,
        at: 700,
        entry: ChangeEntry {
            repo: None,
            subject: "list terminals".to_owned(),
            field: "fault".to_owned(),
            old: Some("failed in 6 passes".to_owned()),
            new: None,
            reason: None,
        },
    };

    // Execute
    let drawn = verb_and_tone(&DaemonEvent::Changed { change: &ended });

    // Assert
    assert_eq!(drawn, ("changed", LogTone::Plain));
}
