use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use proptest::prelude::*;

use super::{
    EndedCooldown, RecordedPause, Stall, StallNotice, StallReport, StallWatch, UsageLimitPause, Verdict, assess,
};
use crate::adversarial_review::{AgentModel, ChangeReview, ClaimedChange, ReviewId, ReviewState};
use crate::daemon::effect::{Effect, EffectKey, EffectKind, Intent, MessagePurpose, SpecDenial, SpecReturn};
use crate::daemon::overrule::is_overruled;
use crate::daemon::reconciler::Reconciler;
use crate::daemon::world::testing::{ci_verdict, empty_project, passed_pr, paused_issue, queued_issue};
use crate::daemon::world::{
    HARNESS_LABEL, ISSUE_LABEL, LedgerSnapshot, Observed, PULL_REQUEST_LABEL, PassOverlay, ProjectWorld, REPO_LABEL,
    STAGE_LABEL, SourceFailure, SubmittedSpec, WorldDiff, WorldSnapshot, WorldView,
};
use crate::daemon::{DaemonConfig, QueuedIssue, Stage};
use crate::labels::Priority;
use crate::ports::{
    ActivityMark, Checkout, CiFailure, CommitStatus, HeadCi, IssueId, Letter, Mergeability, OpenPullRequest,
    OpenRequest, PressureSpan, RepoId, RequestKind, SpecReview, SpecRuling, SpecVerdict, StatusSource, StatusVerdict,
    StopRequest, TerminalActivity, TerminalInfo, UsageLimit,
};

const NOW: u64 = 1_000_000;
const WORKTREE: &str = "/repo/.agents/worktrees/issue-21";
const BRANCH: &str = "egregore/issue-21";

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn minutes_ago(minutes: u64) -> u64 {
    NOW - minutes * 60
}

/// Returns `event` as the ledger records it for the terminal of a [`Scene`].
fn recorded(event: &str) -> String {
    format!("{event}, terminal started at {}", minutes_ago(300))
}

/// One agent in one project, seen at `NOW` with a stall window of 30 minutes.
struct Scene {
    project: ProjectWorld,
    terminal: TerminalInfo,
    /// Other live terminals, such as agents holding harness slots elsewhere.
    others: Vec<TerminalInfo>,
    ledger: LedgerSnapshot,
    overlay: PassOverlay,
}

impl Scene {
    fn agent(stage: &str, work: (&str, &str), state: &str) -> Self {
        let issue = QueuedIssue {
            title: "Add a flag".to_owned(),
            priority: Priority::Position(1),
            ..queued_issue(repo(), IssueId::GitHub(21), Stage::InProgress)
        };
        let project = ProjectWorld {
            spec_enabled: true,
            issues: Observed::Fresh(vec![issue]),
            checkouts: Observed::Fresh(vec![
                Checkout {
                    path: PathBuf::from("/repo"),
                    branch: "main".to_owned(),
                    head: "base000".to_owned(),
                    fingerprint: None,
                },
                Checkout {
                    path: PathBuf::from(WORKTREE),
                    branch: BRANCH.to_owned(),
                    head: "abc1234".to_owned(),
                    fingerprint: None,
                },
            ]),
            stacked_prs: Observed::Fresh(Vec::new()),
            ..empty_project(repo())
        };
        let terminal = TerminalInfo {
            address: "t-agent".to_owned(),
            name: Some("agent".to_owned()),
            cwd: PathBuf::from(WORKTREE),
            status_state: state.to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), repo().to_string()),
                (STAGE_LABEL.to_owned(), stage.to_owned()),
                (work.0.to_owned(), work.1.to_owned()),
            ]),
            activity: TerminalActivity {
                started_at_epoch_secs: Some(minutes_ago(300)),
                status_since_epoch_secs: Some(minutes_ago(300)),
                status_message: Some("Running tests".to_owned()),
                foreground: Some("claude --permission-mode auto".to_owned()),
                usage_limit: None,
            },
        };
        let scene = Self {
            project,
            terminal,
            others: Vec::new(),
            ledger: LedgerSnapshot::default(),
            overlay: PassOverlay::default(),
        };
        scene.quiet_for(31)
    }

    fn spec_agent(state: &str) -> Self {
        let mut scene = Self::agent("spec", (ISSUE_LABEL, "#21"), state);
        scene.ledger.unspecced.insert((repo(), IssueId::GitHub(21)), 0);
        scene
    }

    /// A spec agent told that revision 1 of its spec was denied.
    fn denied_spec_agent(state: &str) -> Self {
        let mut scene = Self::agent("spec", (ISSUE_LABEL, "#21"), state);
        let ruling =
            SpecRuling { verdict: SpecVerdict::Denied, by: "aeon".to_owned(), reason: "No tests.".to_owned(), at: 0 };
        let denial =
            SpecDenial { repo: repo(), issue_id: IssueId::GitHub(21), episode: 0, revision: 1, ruling: ruling.clone() };
        let spec = SubmittedSpec {
            episode: 0,
            revision: 1,
            review: SpecReview::Ruled(ruling),
            delivered: BTreeSet::from([denial.key(SpecReturn::Message)]),
        };
        scene.ledger.awaiting_handover.insert((repo(), IssueId::GitHub(21)), spec);
        scene
    }

    fn implementing_agent(state: &str) -> Self {
        Self::agent("implement", (ISSUE_LABEL, "#21"), state)
    }

    /// A repair agent on pull request #47, whose CI failed at `sha-47` after the daemon gave that head out once.
    fn repair_agent(state: &str) -> Self {
        let mut scene = Self::agent("repair", (PULL_REQUEST_LABEL, "47"), state);
        scene.project.open_prs = Observed::Fresh(vec![pull_request(failed_ci())]);
        scene.ledger.ci_repair_attempts.insert((repo(), 47, "sha-47".to_owned()), 1);
        scene
    }

    /// Marks the agent as showing what it shows now since `minutes` ago.
    fn quiet_for(mut self, minutes: u64) -> Self {
        let TerminalActivity { status_message, foreground, .. } = self.terminal.activity.clone();
        let mark = ActivityMark {
            terminal: self.terminal.address.clone(),
            state: self.terminal.status_state.clone(),
            status_message,
            foreground,
            since: minutes_ago(minutes),
            pressure: Vec::new(),
        };
        self.ledger.activity.insert(mark.terminal.clone(), mark);
        self
    }

    /// Holds the agent back for lack of memory from `from` to `until` minutes ago.
    fn held_back(mut self, from: u64, until: u64) -> Self {
        for mark in self.ledger.activity.values_mut() {
            mark.pressure.push(PressureSpan { from: minutes_ago(from), until: minutes_ago(until) });
        }
        self
    }

    /// Returns a silent working agent that shows no status message, as Claude Code does in the sandbox.
    fn silent_agent(minutes: u64) -> Self {
        let mut scene = Self::implementing_agent("working");
        scene.terminal.activity.status_message = None;
        scene.terminal.activity.foreground = Some("bwrap".to_owned());
        scene.quiet_for(minutes)
    }

    fn asked_to_stop(mut self) -> Self {
        self.ledger.stop_requests.push(StopRequest::of(&self.terminal, minutes_ago(31)));
        self
    }

    fn nudged(mut self, event: &str, minutes: u64) -> Self {
        let subject = self.subject();
        self.ledger.nudges.insert((subject, recorded(event)), minutes_ago(minutes));
        self
    }

    fn subject(&self) -> String {
        format!("acme/app {} t-agent", self.subject_work())
    }

    fn subject_work(&self) -> String {
        let label = |key: &str| self.terminal.labels.get(key).cloned().unwrap_or_default();
        match label(STAGE_LABEL).as_str() {
            "repair" => format!("repair pull request {}", label(PULL_REQUEST_LABEL)),
            stage => format!("{stage} {}", label(ISSUE_LABEL)),
        }
    }

    /// Shows the agent's harness usage-limit notice on its screen, resetting at `resets_at` when it shows a time.
    fn paused_until(mut self, resets_at: Option<u64>) -> Self {
        let notice = "∷ Usage limit reached · set to continue automatically at 7pm".to_owned();
        self.terminal.activity.usage_limit = Some(UsageLimit { notice, resets_at });
        self
    }

    fn with_recorded_pause(self, resets_at: u64, rested_at: u64) -> Self {
        let subject = self.subject();
        self.with_recorded_pause_of(&subject, resets_at, rested_at)
    }

    fn with_recorded_pause_of(mut self, subject: &str, resets_at: u64, rested_at: u64) -> Self {
        let pause = RecordedPause { resets_at, rested_at };
        self.ledger.usage_limit_pauses.entry(subject.to_owned()).or_default().push(pause);
        self
    }

    /// Records that the operator ended claude's cooldown at `ended_at`, which had run until `until`.
    fn with_ended_cooldown(mut self, ended_at: u64, until: u64) -> Self {
        let end = EndedCooldown { ended_at, until };
        self.ledger.ended_cooldowns.entry("claude".to_owned()).or_default().push(end);
        self
    }

    /// Sets when the agent's terminal started and when the agent last went to rest.
    fn started_and_rested_at(mut self, started_at: Option<u64>, rested_at: u64) -> Self {
        self.terminal.activity.started_at_epoch_secs = started_at;
        self.terminal.activity.status_since_epoch_secs = Some(rested_at);
        self
    }

    fn records_a_pause(&self) -> bool {
        self.intents().iter().any(|intent| recorded_pause(intent).is_some())
    }

    fn with_open_prs(mut self, prs: Vec<OpenPullRequest>) -> Self {
        self.project.open_prs = Observed::Fresh(prs);
        self
    }

    fn intents(&self) -> Vec<Intent> {
        self.view_with(|view| StallWatch.reconcile(view))
    }

    fn verdict(&self) -> Option<Verdict> {
        self.view_with(|view| assess(view, &self.terminal).map(|assessment| assessment.verdict))
    }

    fn view_with<T>(&self, look: impl Fn(&WorldView<'_>) -> T) -> T {
        let config =
            DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\nstall_minutes = 30\n")
                .expect("config");
        let snapshot = WorldSnapshot {
            projects: vec![self.project.clone()],
            terminals: [vec![self.terminal.clone()], self.others.clone()].concat(),
            current_hour: 14,
            now_epoch_secs: NOW,
        };
        let diff = WorldDiff::default();
        look(&WorldView {
            config: &config,
            snapshot: &snapshot,
            diff: &diff,
            ledger: &self.ledger,
            overlay: &self.overlay,
        })
    }
}

fn pull_request(ci: HeadCi) -> OpenPullRequest {
    OpenPullRequest { title: "Add a flag".to_owned(), ci, mergeable: Mergeability::Unknown, ..passed_pr(47, BRANCH) }
}

fn failed_ci() -> HeadCi {
    HeadCi::Failed(ci_failure())
}

fn failed_ci_with_a_newer_run() -> HeadCi {
    HeadCi::Failed(CiFailure { has_newer_run: true, ..ci_failure() })
}

fn ci_failure() -> CiFailure {
    CiFailure {
        workflow_name: "CI".to_owned(),
        run_url: "https://ci.example/runs/47".to_owned(),
        run_id: None,
        failed_at_epoch_secs: minutes_ago(60),
        has_newer_run: false,
    }
}

fn nudge(intents: &[Intent]) -> Option<(String, &StallNotice)> {
    match intents {
        [Intent { effect: Effect::MessageAgent { purpose: purpose @ MessagePurpose::Nudge(notice), .. }, .. }] => {
            Some((purpose.message(), notice.as_ref()))
        }
        _ => None,
    }
}

fn recorded_pause(intent: &Intent) -> Option<(&EffectKey, &UsageLimitPause)> {
    match intent {
        Intent { key: Some(key), effect: Effect::RecordUsageLimit(pause), .. } => Some((key, pause.as_ref())),
        _ => None,
    }
}

fn stop(intents: &[Intent]) -> Option<&StallReport> {
    match intents {
        [Intent { effect: Effect::StopAgent(report), .. }] => Some(report.as_ref()),
        _ => None,
    }
}

#[test]
fn a_pause_during_a_pass_overrules_the_stop_of_its_own_stalled_agent_and_of_no_other() {
    // Setup
    let scene = Scene::spec_agent("idle").nudged("no spec in episode 0", 31);
    let intents = scene.intents();
    let paused = |number| paused_issue(repo(), IssueId::GitHub(number));

    // Execute
    let overruled = [21, 22]
        .map(|number| scene.view_with(|view| is_overruled(view, &paused(number), &BTreeMap::new(), &intents[0])));

    // Assert
    assert!(stop(&intents).is_some(), "{intents:?}");
    assert_eq!(overruled, [true, false]);
}

#[test]
fn a_spec_agent_idle_past_its_window_with_no_spec_is_nudged_to_submit_one() {
    let scene = Scene::spec_agent("idle");

    let intents = scene.intents();

    let (message, notice) = nudge(&intents).expect("one nudge");
    assert_eq!(notice.stall, Stall::NoSpec { episode: 0 });
    assert!(message.contains("`egregore spec submit 21 --file <path>`"), "{message}");
    assert!(message.contains("`egregore spec submit 21 --blocked \"<reason>\"`"), "{message}");
    assert!(!message.contains("{{"), "{message}");
    let key = intents[0].key.as_ref().expect("keyed");
    assert_eq!(
        (key.kind, key.subject.as_str(), key.event.clone()),
        (EffectKind::Nudge, "acme/app spec #21 t-agent", recorded("no spec in episode 0"))
    );
}

#[test]
fn a_spec_agent_that_rests_on_a_denied_spec_is_nudged_once_it_was_told() {
    // Setup
    let told = Scene::denied_spec_agent("idle");
    let mut untold = Scene::denied_spec_agent("idle");
    for spec in untold.ledger.awaiting_handover.values_mut() {
        spec.delivered.clear();
    }

    // Execute
    let intents = told.intents();
    let before_the_denial_arrives = untold.intents();

    // Assert
    let (message, notice) = nudge(&intents).expect("one nudge");
    assert_eq!(notice.stall, Stall::DeniedSpec { episode: 0, revision: 1 });
    assert!(message.contains("with no new spec since revision 1 was denied"), "{message}");
    assert!(message.contains("`egregore spec submit 21 --file <path>`"), "{message}");
    assert!(before_the_denial_arrives.is_empty(), "{before_the_denial_arrives:?}");
}

#[test]
fn a_spec_agent_a_minute_short_of_its_window_is_left_alone_and_one_at_its_window_is_nudged() {
    let short = Scene::spec_agent("idle").quiet_for(29);
    let at_window = Scene::spec_agent("idle").quiet_for(30);

    assert!(short.intents().is_empty());
    assert_eq!(short.verdict(), Some(Verdict::Waiting));
    assert!(nudge(&at_window.intents()).is_some());
}

#[test]
fn a_spec_agent_whose_issue_went_back_to_the_maintainer_is_waiting() {
    let mut scene = Scene::spec_agent("done");
    if let Observed::Fresh(issues) = &mut scene.project.issues {
        issues[0].stage = Stage::UnderSpecified;
    }

    assert!(scene.intents().is_empty());
    assert_eq!(scene.verdict(), Some(Verdict::Waiting));
}

#[test]
fn an_implementing_agent_idle_past_its_window_without_a_pull_request_is_nudged_to_open_one() {
    let scene = Scene::implementing_agent("idle");

    let intents = scene.intents();

    let (message, notice) = nudge(&intents).expect("one nudge");
    assert_eq!(notice.stall, Stall::NoPullRequest);
    assert!(message.contains("open the pull request"), "{message}");
    assert!(!message.contains("{{"), "{message}");
    assert!(Scene::implementing_agent("error").quiet_for(29).intents().is_empty());
}

#[test]
fn the_implementing_agent_is_not_stalled_while_its_change_waits_for_a_review() {
    let waits_for = |state, delivered_at| {
        // Setup
        let mut scene = Scene::implementing_agent("idle").quiet_for(600);
        let change = ClaimedChange { repo: repo(), issue: IssueId::GitHub(21), episode: 0 };
        scene.ledger.claim_episodes.insert((repo(), IssueId::GitHub(21)), 1);
        scene.ledger.change_reviews.push(ChangeReview {
            id: ReviewId { change, number: 1 },
            branch: BRANCH.to_owned(),
            commit: "abc1234".to_owned(),
            author: AgentModel { harness: "claude".to_owned(), model: None },
            reviewer: None,
            terminal: None,
            state,
            failed_starts: 0,
            question: None,
            answered_case: None,
            delivered_at,
            closed_at: None,
            findings: Vec::new(),
        });

        // Execute
        scene.verdict()
    };

    // Assert
    for state in [ReviewState::Requested, ReviewState::Running, ReviewState::Reported, ReviewState::Skipped] {
        assert_eq!(waits_for(state, None), Some(Verdict::Waiting), "{state:?}");
        assert_eq!(waits_for(state, Some(NOW)), Some(Verdict::Stalled(Stall::NoPullRequest)), "{state:?}, delivered");
    }
}

#[test]
fn a_reviewer_that_waits_for_a_person_is_neither_nudged_nor_stopped() {
    // Setup
    let blocked = Scene::agent("review", (ISSUE_LABEL, "#21"), "blocked").quiet_for(600);
    let working = Scene::agent("review", (ISSUE_LABEL, "#21"), "working").quiet_for(600);

    // Execute
    let verdicts = [blocked.verdict(), working.verdict()];

    // Assert
    assert_eq!(verdicts, [Some(Verdict::Waiting), Some(Verdict::Stalled(Stall::SameStatus))]);
}

#[test]
fn an_agent_whose_issue_is_in_review_is_watched_as_one_in_progress() {
    let mut scene = Scene::implementing_agent("idle");
    if let Observed::Fresh(issues) = &mut scene.project.issues {
        issues[0].stage = Stage::InReview;
    }

    let intents = scene.intents();

    assert_eq!(nudge(&intents).map(|(_, notice)| &notice.stall), Some(&Stall::NoPullRequest));
}

#[test]
fn an_implementing_agent_with_an_open_pull_request_waits_on_ci_review_triage_and_the_maintainer() {
    let held = ci_verdict("failure", "Held by diff");
    for ci in [HeadCi::Unfinished, failed_ci(), HeadCi::Passed] {
        for review_triage in [None, Some(held.clone())] {
            let pr = OpenPullRequest { review_triage: review_triage.clone(), ..pull_request(ci.clone()) };
            let scene = Scene::implementing_agent("idle").quiet_for(600).with_open_prs(vec![pr]);

            assert!(scene.intents().is_empty(), "{ci:?} {review_triage:?}");
            assert_eq!(scene.verdict(), Some(Verdict::Waiting), "{ci:?} {review_triage:?}");
        }
    }
}

#[test]
fn a_repair_agent_idle_while_the_head_it_was_given_stays_red_is_nudged_to_push_a_fix() {
    let scene = Scene::repair_agent("done");

    let intents = scene.intents();

    let (message, notice) = nudge(&intents).expect("one nudge");
    assert_eq!(notice.stall, Stall::RedCi { pr_number: 47, head_sha: "sha-47".to_owned() });
    assert!(message.contains(&format!("Push a fix to `{BRANCH}` for the CI failure at sha-47.")), "{message}");
    assert!(!message.contains("{{"), "{message}");
    assert!(Scene::repair_agent("done").quiet_for(29).intents().is_empty());
}

#[test]
fn a_repair_agent_waits_on_a_head_it_pushed_itself_or_on_a_newer_run() {
    let mut pushed = Scene::repair_agent("idle");
    pushed.ledger.ci_repair_attempts.clear();
    let rerun = Scene::repair_agent("idle").with_open_prs(vec![pull_request(failed_ci_with_a_newer_run())]);
    let green = Scene::repair_agent("idle").with_open_prs(vec![pull_request(HeadCi::Passed)]);

    for scene in [pushed, rerun, green] {
        assert!(scene.intents().is_empty());
        assert_eq!(scene.verdict(), Some(Verdict::Waiting));
    }
}

#[test]
fn a_working_agent_stuck_on_one_status_and_command_is_nudged_to_change_approach_or_carry_on() {
    let scene = Scene::implementing_agent("working");

    let intents = scene.intents();

    let (message, notice) = nudge(&intents).expect("one nudge");
    assert_eq!(notice.stall, Stall::SameStatus);
    assert!(
        message.contains("working 31m on the same status \"Running tests\" in claude --permission-mode auto"),
        "{message}"
    );
    assert!(message.contains("If you are stuck, change approach. If this step really runs this long, carry on."));
    assert!(!message.contains("{{"), "{message}");
    assert_eq!(
        intents[0].key.as_ref().map(|k| k.event.clone()),
        Some(recorded(&format!("same status since {}", minutes_ago(31))))
    );
}

#[test]
fn a_working_agent_whose_status_or_state_moved_within_its_window_is_acting() {
    let message_moved = Scene::implementing_agent("working").quiet_for(10);
    let mut state_moved = Scene::implementing_agent("working");
    state_moved.terminal.activity.status_since_epoch_secs = Some(minutes_ago(10));
    let short_of_window = Scene::implementing_agent("working").quiet_for(29);

    for scene in [message_moved, state_moved, short_of_window] {
        assert!(scene.intents().is_empty());
        assert_eq!(scene.verdict(), Some(Verdict::Acting));
    }
}

#[test]
fn a_resting_agent_whose_harness_has_no_free_slot_gets_its_nudge_on_a_later_pass() {
    let mut scene = Scene::implementing_agent("idle");
    let elsewhere = TerminalInfo {
        address: "t-other".to_owned(),
        cwd: PathBuf::from("/elsewhere"),
        status_state: "working".to_owned(),
        ..scene.terminal.clone()
    };
    scene.others.push(elsewhere);

    let intents = scene.intents();

    let [Intent { key: None, effect: Effect::HoldMessage(held), .. }] = intents.as_slice() else {
        panic!("one held nudge, unkeyed so the next pass tries again: {intents:?}");
    };
    assert_eq!(
        (held.terminal.as_str(), held.about.as_str(), held.reason.as_str()),
        ("t-agent", "a stall nudge (no pull request)", "no free claude slot (1 of 1 held)")
    );
}

#[test]
fn an_agent_still_stalled_a_window_after_its_nudge_is_stopped_with_a_report() {
    let scene = Scene::implementing_agent("idle").nudged("no pull request", 31);

    let intents = scene.intents();

    let report = stop(&intents).expect("one stop");
    assert_eq!((report.stall.clone(), report.nudged_at), (Stall::NoPullRequest, minutes_ago(31)));
    let key = intents[0].key.as_ref().expect("keyed");
    assert_eq!((key.kind, key.event.clone()), (EffectKind::Stop, recorded("no pull request")));
    assert!(stop(&Scene::implementing_agent("idle").nudged("no pull request", 30).intents()).is_some());
}

#[test]
fn an_agent_asked_to_stop_is_neither_nudged_nor_stopped_however_long_it_rests() {
    // Setup
    let unnudged = Scene::implementing_agent("idle").asked_to_stop();
    let nudged = Scene::implementing_agent("idle").nudged("no pull request", 31).asked_to_stop();

    // Execute
    let seen = [&unnudged, &nudged].map(|scene| (scene.verdict(), scene.intents().len()));

    // Assert
    assert_eq!(seen, [(Some(Verdict::Waiting), 0), (Some(Verdict::Waiting), 0)]);
}

#[test]
fn a_nudge_inside_its_window_is_left_to_work_and_a_new_stall_gets_its_own_nudge() {
    let waiting = Scene::implementing_agent("idle").nudged("no pull request", 29);
    let other_stall = Scene::implementing_agent("idle").nudged("same status since 5", 31);

    assert!(waiting.intents().is_empty());
    let intents = other_stall.intents();
    let (_, notice) = nudge(&intents).expect("a nudge for the new stall");
    assert_eq!(notice.stall, Stall::NoPullRequest);
}

#[test]
fn an_agent_messaged_this_pass_or_seen_through_a_failed_read_is_not_judged() {
    let mut messaged = Scene::implementing_agent("idle");
    messaged.overlay.message_terminal("t-agent");
    let mut no_checkouts = Scene::implementing_agent("idle");
    no_checkouts.project.checkouts =
        Observed::Failed(SourceFailure { call: "list checkouts", message: "git failed".to_owned() });
    let mut no_issues = Scene::spec_agent("idle");
    no_issues.project.issues = Observed::Failed(SourceFailure { call: "list open issues", message: "502".to_owned() });
    let mut no_prs = Scene::repair_agent("idle");
    no_prs.project.open_prs = Observed::Skipped;
    let mut no_mark = Scene::implementing_agent("idle");
    no_mark.ledger.activity.clear();

    for scene in [messaged, no_checkouts, no_issues, no_prs, no_mark] {
        assert!(scene.intents().is_empty());
        assert_eq!(scene.verdict(), None);
    }
}

#[test]
fn the_nudge_is_one_line_naming_the_stage_what_the_daemon_saw_and_the_stop() {
    let mut scene = Scene::spec_agent("idle");
    scene.terminal.activity.status_message = Some("Wrote the spec\nto /tmp/spec.md".to_owned());
    scene.terminal.activity.foreground = Some(format!("claude --permission-mode auto {}", "word ".repeat(40)));
    let scene = scene.quiet_for(31);

    let intents = scene.intents();
    let (message, _) = nudge(&intents).expect("one nudge");

    assert!(!message.contains('\n'), "{message}");
    assert!(message.starts_with("Egregore stall watch: you are the spec agent for acme/app#21, and you have been idle 31m with no spec submitted for claim episode 0, last status \"Wrote the spec to /tmp/spec.md\", foreground claude --permission-mode auto word"), "{message}");
    assert!(message.contains("word…. Submit the spec"), "{message}");
    assert!(message.ends_with("If you are still stalled in 30 minutes, the daemon closes this terminal, and then resumes the session or asks the operator."), "{message}");
}

#[test]
fn the_report_names_the_stall_its_session_the_nudge_the_branch_and_the_pull_request() {
    let scene = Scene::implementing_agent("working").nudged(&format!("same status since {}", minutes_ago(31)), 31);
    let intents = scene.intents();
    let report = stop(&intents).expect("one stop");

    let comment = report.report();

    for part in [
        "- **Stage:** implement\n",
        "- **Stall:** working 31m on the same status \"Running tests\" in claude --permission-mode auto\n",
        "- **Last status message:** \"Running tests\"\n",
        "- **Foreground command:** `claude --permission-mode auto`\n",
        "- **Nudge:** sent 31m before the stop\n",
        "- **Last commit:** abc1234 on egregore/issue-21\n",
        "- **Pull request:** none",
    ] {
        assert!(comment.contains(part), "{part} in {comment}");
    }
}

#[test]
fn a_stopped_repair_agent_releases_no_issue() {
    // Setup
    let scene = Scene::repair_agent("idle").nudged("red CI at sha-47", 40);

    // Execute
    let intents = scene.intents();

    // Assert
    let report = stop(&intents).expect("one stop");
    assert_eq!(report.observation.claimed_issue(), None);
}

#[test]
fn an_agent_paused_at_its_usage_limit_waits_for_the_reset_without_a_nudge_or_stop() {
    let scene = Scene::implementing_agent("done").paused_until(Some(NOW + 3600)).nudged("no pull request", 40);

    let intents = scene.intents();

    assert_eq!(scene.verdict(), Some(Verdict::Waiting));
    let [paused] = intents.as_slice() else { panic!("only the pause is recorded: {intents:?}") };
    let (key, pause) = recorded_pause(paused).expect("a recorded pause");
    let until = format!("until {}, resting since {}", NOW + 3600, minutes_ago(300));
    assert_eq!(
        (key.kind, key.subject.as_str(), key.event.as_str()),
        (EffectKind::UsageLimit, "acme/app implement #21 t-agent", until.as_str())
    );
    assert_eq!((pause.agent.harness.as_str(), pause.limit.resets_at), ("claude", Some(NOW + 3600)));
}

#[test]
fn an_agent_still_showing_its_limit_after_the_reset_time_is_judged_as_stalled() {
    let scene = Scene::implementing_agent("done").paused_until(Some(NOW - 60));

    let intents = scene.intents();

    assert_eq!(scene.verdict(), Some(Verdict::Stalled(Stall::NoPullRequest)));
    let [nudged] = intents.as_slice() else { panic!("only a nudge, and no pause past its reset: {intents:?}") };
    assert_eq!(nudge(std::slice::from_ref(nudged)).map(|(_, notice)| notice.stall.clone()), Some(Stall::NoPullRequest));
}

#[test]
fn an_agent_paused_with_no_reset_time_is_judged_as_stalled_and_its_pause_names_when_it_rested() {
    let scene = Scene::implementing_agent("done").paused_until(None);

    let intents = scene.intents();

    assert_eq!(scene.verdict(), Some(Verdict::Stalled(Stall::NoPullRequest)));
    let (key, _) = intents.first().and_then(recorded_pause).expect("a recorded pause first");
    assert_eq!(key.event, format!("no reset time, resting since {}", minutes_ago(300)));
    assert_eq!(intents.len(), 2, "{intents:?}");
}

#[test]
fn an_agent_paused_with_no_rest_time_records_no_pause() {
    let mut scene = Scene::implementing_agent("done").paused_until(None);
    scene.terminal.activity.status_since_epoch_secs = None;

    let intents = scene.intents();

    assert!(intents.iter().all(|intent| recorded_pause(intent).is_none()), "{intents:?}");
}

#[test]
fn a_notice_without_a_reset_time_records_no_pause_once_the_recorded_reset_of_the_same_rest_passed() {
    for resets_at in [minutes_ago(54), NOW] {
        let scene =
            Scene::implementing_agent("done").paused_until(None).with_recorded_pause(resets_at, minutes_ago(300));

        let intents = scene.intents();

        let (_, notice) = nudge(&intents).expect("only a nudge");
        assert_eq!(notice.stall, Stall::NoPullRequest);
    }
}

#[test]
fn an_agent_that_worked_since_its_recorded_pause_records_a_new_one_without_a_reset_time() {
    let scene =
        Scene::implementing_agent("done").paused_until(None).with_recorded_pause(minutes_ago(320), minutes_ago(400));

    let intents = scene.intents();

    let (key, pause) = intents.first().and_then(recorded_pause).expect("a recorded pause first");
    assert_eq!(key.event, format!("no reset time, resting since {}", minutes_ago(300)));
    assert_eq!(pause.limit.resets_at, None);
}

#[test]
fn a_recorded_pause_still_ahead_of_its_reset_or_of_another_agent_does_not_hide_a_notice_without_a_time() {
    let rested_at = minutes_ago(300);
    let still_ahead = Scene::implementing_agent("done").paused_until(None).with_recorded_pause(NOW + 1, rested_at);
    let another_agent = Scene::implementing_agent("done").paused_until(None).with_recorded_pause_of(
        "acme/app implement #21 t-other",
        minutes_ago(54),
        rested_at,
    );

    let recorded =
        [still_ahead, another_agent].map(|scene| scene.intents().iter().any(|i| recorded_pause(i).is_some()));

    assert_eq!(recorded, [true, true]);
}

#[test]
fn a_recorded_pause_reads_back_its_own_event_and_no_other_form() {
    let pause = RecordedPause { resets_at: 123, rested_at: 45 };
    let others = [
        "until 123",
        "no reset time, resting since 5",
        "until soon, resting since 45",
        "until 123, resting since lunch",
    ];

    let read_back = RecordedPause::parse(&pause.event());
    let unread = others.map(RecordedPause::parse);

    assert_eq!(read_back, Some(pause));
    assert_eq!(unread, [None; 4]);
}

const RESETS_AT: u64 = NOW + 3_600;

/// An agent whose terminal started 300 minutes ago, which rests since `rested_at` and shows a limit until `resets_at`,
/// after the operator ended a cooldown until [`RESETS_AT`] 20 minutes ago.
fn paused_after_an_end(rested_at: u64, resets_at: Option<u64>) -> Scene {
    Scene::implementing_agent("done")
        .paused_until(resets_at)
        .started_and_rested_at(Some(minutes_ago(300)), rested_at)
        .with_ended_cooldown(minutes_ago(20), RESETS_AT)
}

#[test]
fn a_notice_from_a_rest_before_the_operator_ended_the_cooldown_records_no_pause() {
    // Setup
    let scenes = [Some(RESETS_AT), Some(RESETS_AT + 60), None]
        .map(|resets_at| [minutes_ago(30), minutes_ago(20)].map(|rested_at| paused_after_an_end(rested_at, resets_at)));

    // Execute
    let recorded = scenes.map(|scenes| scenes.map(|scene| scene.records_a_pause()));

    // Assert
    assert_eq!(recorded, [[false; 2]; 3]);
}

#[test]
fn a_notice_after_a_later_rest_is_old_only_when_its_reset_time_is_that_of_the_ended_cooldown() {
    // Setup
    let resets = [Some(RESETS_AT), Some(RESETS_AT + 60), None];

    // Execute
    let recorded = resets.map(|resets_at| paused_after_an_end(minutes_ago(5), resets_at).records_a_pause());

    // Assert
    assert_eq!(recorded, [false, true, true]);
}

#[test]
fn a_notice_on_a_terminal_that_started_after_the_end_records_a_pause() {
    // Setup
    let starts = [None, Some(minutes_ago(20)), Some(minutes_ago(19))];
    let scenes = starts.map(|started_at| {
        paused_after_an_end(minutes_ago(5), Some(RESETS_AT)).started_and_rested_at(started_at, minutes_ago(5))
    });

    // Execute
    let recorded = scenes.map(|scene| scene.records_a_pause());

    // Assert
    assert_eq!(recorded, [false, false, true]);
}

#[test]
fn a_notice_after_a_later_rest_is_old_when_it_repeats_a_pause_from_before_the_end() {
    // Setup
    let (before, after) = (minutes_ago(40), minutes_ago(5));
    let countdown = 7_000;
    let shows = |resets_at, paused_until, paused_at| {
        paused_after_an_end(after, Some(resets_at)).with_recorded_pause(paused_until, paused_at)
    };
    let scenes = [
        shows(RESETS_AT + 60, RESETS_AT + 60, before),
        shows(after + countdown, before + countdown, before),
        shows(after + countdown + 1, before + countdown, before),
        shows(after + countdown, after - 60 + countdown, after - 60),
    ];

    // Execute
    let recorded = scenes.map(|scene| scene.records_a_pause());

    // Assert
    assert_eq!(
        recorded,
        [false, false, true, true],
        "the same clock time, the same countdown, another countdown, and a pause from after the end"
    );
}

#[test]
fn an_ended_cooldown_of_another_harness_covers_no_notice() {
    // Setup
    let mut scene = paused_after_an_end(minutes_ago(30), Some(RESETS_AT));
    let ends = scene.ledger.ended_cooldowns.remove("claude").expect("claude's end");
    scene.ledger.ended_cooldowns.insert("pi".to_owned(), ends);

    // Execute
    let recorded = scene.records_a_pause();

    // Assert
    assert!(recorded);
}

#[test]
fn an_ended_cooldown_reads_back_no_other_form() {
    // Setup
    let others = ["ended at 5", "until 9", "ended at noon, until 9", "ended at 5, until late"];

    // Execute
    let read = others.map(EndedCooldown::parse);

    // Assert
    assert_eq!(read, [None; 4]);
}

proptest! {
    #[test]
    fn an_ended_cooldown_reads_back_its_own_event(ended_at in any::<u64>(), until in any::<u64>()) {
        // Setup
        let end = EndedCooldown { ended_at, until };

        // Execute
        let read_back = EndedCooldown::parse(&end.event());

        // Assert
        prop_assert_eq!(read_back, Some(end));
    }

    #[test]
    fn every_notice_of_a_rest_at_or_before_the_end_is_old(
        (ended_at, rested_at) in any::<u64>().prop_flat_map(|ended_at| (Just(ended_at), 0..=ended_at)),
        until in any::<u64>(),
        resets_at in any::<Option<u64>>(),
        started_at in any::<Option<u64>>(),
    ) {
        // Setup
        let scene = Scene::implementing_agent("done").started_and_rested_at(started_at, rested_at);
        let limit = UsageLimit { notice: "Usage limit reached".to_owned(), resets_at };

        // Execute
        let is_old = EndedCooldown { ended_at, until }.covers(&scene.terminal, &limit, rested_at, &[]);

        // Assert
        prop_assert!(is_old);
    }
}

#[test]
fn an_agent_that_waits_for_an_answer_or_has_yet_to_hear_it_is_never_stalled() {
    // Setup
    let request = |agent: &str| OpenRequest {
        id: "thr-7".to_owned(),
        agent: agent.to_owned(),
        asked_at: minutes_ago(300),
        kind: RequestKind::Approval { title: "Approve changes to 1 file".to_owned() },
    };
    let mut asking = Scene::implementing_agent("idle").quiet_for(300);
    asking.ledger.open_requests = vec![request("another"), request("agent")];
    let mut unheard = Scene::implementing_agent("idle").quiet_for(300);
    let letter = Letter {
        id: "thr-7 verdict".to_owned(),
        subject: "thr-7".to_owned(),
        about: "approved by xarillian".to_owned(),
        text: "Go on.".to_owned(),
        addressees: BTreeSet::new(),
    };
    unheard.ledger.letters.insert("agent".to_owned(), vec![letter]);
    let mut others_question = Scene::implementing_agent("idle").quiet_for(300);
    others_question.ledger.open_requests = vec![request("another")];

    // Execute
    let verdicts = [&asking, &unheard, &others_question].map(Scene::verdict);

    // Assert
    assert_eq!(
        verdicts,
        [Some(Verdict::Waiting), Some(Verdict::Waiting), Some(Verdict::Stalled(Stall::NoPullRequest))]
    );
}

#[test]
fn a_spec_agent_told_about_an_earlier_revision_is_not_expected_to_act_on_the_latest() {
    // Setup
    let mut scene = Scene::denied_spec_agent("idle").quiet_for(300);
    for spec in scene.ledger.awaiting_handover.values_mut() {
        spec.revision = 2;
    }

    // Execute
    let verdict = scene.verdict();

    // Assert
    assert_eq!(verdict, Some(Verdict::Waiting));
}

#[test]
fn a_stop_report_says_how_the_pull_requests_ci_review_triage_and_lints_stand() {
    // Setup
    let lints = CommitStatus {
        verdict: StatusVerdict {
            state: "failure".to_owned(),
            description: "Lints failed: comments".to_owned(),
            source: StatusSource::Forge(None),
        },
        target_url: String::new(),
        created_at_epoch_secs: 0,
    };
    let linted = OpenPullRequest { lints: Some(lints), ..pull_request(failed_ci()) };
    let scene = || Scene::repair_agent("done").with_open_prs(vec![linted.clone()]);

    // Execute
    let intents = scene().nudged("red CI at sha-47", 31).intents();

    // Assert
    let comment = stop(&intents).expect("one stop").report();
    let state =
        format!("#47, CI {}, review triage not posted, Lints failure: Lints failed: comments", failed_ci().describe());
    assert!(comment.contains(&state), "{comment}");
}

#[test]
fn time_under_memory_pressure_does_not_count_toward_the_window_before_the_nudge() {
    // Setup
    let short_of_window = Scene::silent_agent(49).held_back(40, 20);
    let at_window = Scene::silent_agent(50).held_back(40, 20);

    // Execute
    let verdict = short_of_window.verdict();
    let intents = at_window.intents();

    // Assert
    assert_eq!(verdict, Some(Verdict::Acting));
    let (message, _) = nudge(&intents).expect("one nudge");
    assert!(
        message.contains("working 30m with no status message in bwrap, not counting 20m of memory pressure. "),
        "{message}"
    );
}

#[test]
fn memory_pressure_after_the_nudge_delays_the_stop_by_the_time_it_lasted() {
    // Setup
    let nudged = |minutes: u64| {
        let quiet = minutes + 30;
        let scene = Scene::silent_agent(quiet).held_back(minutes - 5, minutes - 15);
        scene.nudged(&format!("same status since {}", minutes_ago(quiet)), minutes)
    };

    // Execute
    let [early, due] = [39, 40].map(|minutes| nudged(minutes).intents());

    // Assert
    assert!(early.is_empty(), "{early:?}");
    let comment = stop(&due).expect("one stop").report();
    let stall = "- **Stall:** working 1h0m with no status message in bwrap, not counting 10m of memory pressure\n";
    assert!(comment.contains(stall), "{comment}");
    assert!(comment.contains("- **Nudge:** sent 40m before the stop\n"), "{comment}");
}

#[test]
fn memory_pressure_keeps_the_event_of_the_stall_so_the_agent_gets_no_second_nudge() {
    // Setup
    let event = format!("same status since {}", minutes_ago(50));
    let before = Scene::silent_agent(50);
    let after = Scene::silent_agent(50).held_back(15, 5).nudged(&event, 20);

    // Execute
    let (nudged, later) = (before.intents(), after.intents());

    // Assert
    assert_eq!(nudged[0].key.as_ref().map(|key| key.event.clone()), Some(recorded(&event)));
    assert!(later.is_empty(), "{later:?}");
}

proptest! {
    #[test]
    fn quiet_time_leaves_out_exactly_the_pressure_within_it(
        quiet_for_secs in 0_u64..200,
        spans in prop::collection::vec((0_u64..400, 0_u64..60), 0..6),
        outside in prop::collection::vec((0_u64..100, 0_u64..60), 0..4),
    ) {
        // Setup
        let quiet_since = NOW - quiet_for_secs;
        let within: Vec<PressureSpan> = spans
            .into_iter()
            .map(|(from, length)| PressureSpan { from: NOW - from, until: NOW - from + length })
            .collect();
        let before = outside.iter().map(|(gap, length)| PressureSpan { from: quiet_since - gap - length, until: quiet_since - gap });
        let after = outside.iter().map(|(gap, length)| PressureSpan { from: NOW + gap, until: NOW + gap + length });
        let quiet_secs = |pressure: Vec<PressureSpan>| {
            let mut scene = Scene::silent_agent(0);
            scene.terminal.activity.status_since_epoch_secs = None;
            for mark in scene.ledger.activity.values_mut() {
                mark.since = quiet_since;
                mark.pressure.clone_from(&pressure);
            }
            let assessment = scene.view_with(|view| assess(view, &scene.terminal)).expect("judged");
            assessment.observation.quiet_secs()
        };

        // Execute
        let alone = quiet_secs(within.clone());
        let with_outside = quiet_secs(before.chain(within.iter().copied()).chain(after).collect());

        // Assert
        let held = |second: &u64| within.iter().any(|span| (span.from..span.until).contains(second));
        let counted = (quiet_since..NOW).filter(|second| !held(second)).count();
        prop_assert_eq!(usize::try_from(alone).expect("seconds"), counted);
        prop_assert!(alone <= quiet_for_secs);
        prop_assert_eq!(with_outside, alone);
    }
}

#[test]
fn a_nudge_and_a_stop_in_an_earlier_terminal_at_the_same_address_do_not_count_for_a_resumed_session() {
    // Setup
    let mut scene = Scene::implementing_agent("idle").nudged("no pull request", 31);
    let earlier = scene.intents()[0].key.clone();
    scene.terminal.activity.started_at_epoch_secs = Some(minutes_ago(200));

    // Execute
    let intents = scene.intents();

    // Assert
    let [intent] = intents.as_slice() else { panic!("one intent: {intents:?}") };
    assert_eq!(intent.key.as_ref().map(|key| key.kind), Some(EffectKind::Nudge));
    assert_ne!(intent.key, earlier);
}

#[test]
fn a_last_message_too_long_for_a_command_line_keeps_its_end() {
    // Setup
    let scene = Scene::implementing_agent("idle").nudged("no pull request", 31);
    let intents = scene.intents();
    let report = stop(&intents).expect("one stop");
    let long = format!("{}The end is here.", "é".repeat(200_000));

    // Execute
    let kept = report.record(Some(long)).last_message.expect("message");

    // Assert
    assert!(kept.starts_with("[The first 192016 characters are left out.]\n\né"));
    assert!(kept.ends_with("The end is here.") && kept.len() < 20_000, "{}", kept.len());
    assert_eq!(report.record(Some("Short.".to_owned())).last_message.as_deref(), Some("Short."));
}
