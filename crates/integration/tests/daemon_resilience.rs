mod support;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egregore_domain::config::{ProjectConfig, TrackerKind};
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
use egregore_domain::daemon::world::{FINGERPRINT_LABEL, HARNESS_LABEL};
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::{Error, Result};
use egregore_domain::fingerprint::Fingerprint;
use egregore_domain::ports::{
    ActivityMark, AgentLaunchSpec, BranchUpdate, ClassifierOverrideStat, DaemonLog, DecisionFilter,
    DecisionNotificationRecord, DecisionRecord, DeliveryStatus, DemiurgeLaunchSpec, DigestEmail, DigestSnapshot,
    EmailSender, HarnessLauncher, HeldMessage, IssueId, LaunchOutcome, LedgerStore, NamedTab, NewDecision,
    OverrideRecord, ProjectMirrorState, RepoId, Resolution, RunRecord, SleepInhibitor, SnagInput, SnagRecord,
    SpecReviewOutcome, SpecSubmission, StackedBase, StatusVerdict, TabNaming, TerminalActivity, TerminalInfo,
    TriageVerdictRecord, WorktreeManager,
};
use egregore_engine::daemon::{
    DaemonDeps, LoopOptions, ProjectHandle, WaitOptions, WakeReason, regina_hour, run_loop, run_once,
    wait_for_next_pass,
};
use egregore_engine::digest::{DigestDelivery, send_due_digest};
use egregore_forge::github::GitHubAdapter;
use egregore_ledger::SqliteLedger;
use egregore_runtime::herdr::HerdrAdapter;
use egregore_runtime::worktree::LocalWorktreeManager;
use support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    write_standard_classifiers,
};

/// Answers the issue reads of issue triage and of a launch's kickoff prompt.
fn issue_read_response() -> String {
    serde_json::json!({ "data": { "repository": { "issue": {
        "number": 5,
        "title": "Work",
        "body": "Do the work.",
        "status": { "name": "Todo" },
        "labels": { "nodes": [] },
        "blockedBy": { "nodes": [] },
        "comments": { "nodes": [] }
    } } } })
    .to_string()
}

fn setup_repo(prefix: &str) -> Result<(TempRepo, TempRepo)> {
    let bare = TempRepo::new(&format!("{prefix}-origin"))?;
    bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new(prefix)?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write("README.md", "ok\n")?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &bare.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    Ok((bare, work))
}

fn green_ci() -> (u16, String) {
    (
        200,
        serde_json::json!({
            "workflow_runs": [{
                "name": "CI",
                "html_url": "https://github.example/runs/1",
                "conclusion": "success",
                "created_at": "2026-12-04T00:00:00Z"
            }]
        })
        .to_string(),
    )
}

fn active_terminal() -> TerminalInfo {
    TerminalInfo {
        address: "t-active".to_owned(),
        name: Some("worker".to_owned()),
        cwd: PathBuf::from("/tmp/wt"),
        status_state: "working".to_owned(),
        labels: BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]),
        activity: TerminalActivity::default(),
    }
}

fn run_passes(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    inhibitor: &mut dyn SleepInhibitor,
    passes: usize,
    sleep_fn: impl FnMut(Duration),
    connect_digest: impl FnMut() -> Option<DigestDelivery>,
) -> Vec<u8> {
    let mut remaining = passes.saturating_sub(1);
    let mut stderr = Vec::new();
    run_loop(
        config,
        projects,
        deps,
        inhibitor,
        LoopOptions {
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            standby_step: Duration::from_millis(50),
            // 1_796_652_000 is 2026-12-07T14:00:00Z (08:00 America/Regina).
            now_epoch_secs: || 1_796_652_000,
            sleep_fn,
            connect_digest,
            keep_running: || {
                let keep = remaining > 0;
                remaining = remaining.saturating_sub(1);
                keep
            },
            stderr: &mut stderr,
        },
    );
    stderr
}

enum InhibitorMode {
    Healthy,
    Failing,
}

struct FakeInhibitor {
    active: bool,
    mode: InhibitorMode,
}

impl FakeInhibitor {
    fn idle() -> Self {
        Self { active: false, mode: InhibitorMode::Healthy }
    }

    fn held() -> Self {
        Self { active: true, mode: InhibitorMode::Healthy }
    }

    fn failing() -> Self {
        Self { active: false, mode: InhibitorMode::Failing }
    }
}

impl SleepInhibitor for FakeInhibitor {
    fn acquire(&mut self, _reason: &str) -> Result<()> {
        if matches!(self.mode, InhibitorMode::Failing) {
            return Err(Error::Io(std::io::Error::other("systemd-inhibit failed")));
        }
        self.active = true;
        Ok(())
    }

    fn release(&mut self) -> Result<()> {
        if matches!(self.mode, InhibitorMode::Failing) {
            return Err(Error::Io(std::io::Error::other("systemd-inhibit release failed")));
        }
        self.active = false;
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.active
    }
}

struct RecordingLog {
    lines: Mutex<Vec<String>>,
    fail_remaining: AtomicUsize,
}

impl RecordingLog {
    fn new() -> Self {
        Self { lines: Mutex::new(Vec::new()), fail_remaining: AtomicUsize::new(0) }
    }

    fn failing_first_pass(fail_count: usize) -> Self {
        Self { lines: Mutex::new(Vec::new()), fail_remaining: AtomicUsize::new(fail_count) }
    }

    fn messages(&self) -> Vec<String> {
        self.lines.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

impl DaemonLog for RecordingLog {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        if self.fail_remaining.load(Ordering::Relaxed) > 0 {
            self.fail_remaining.fetch_sub(1, Ordering::Relaxed);
            return Err(Error::Io(std::io::Error::other("disk full")));
        }
        self.lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(event.describe(&|secs| format!("<{secs}>")));
        Ok(())
    }
    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }
    fn path(&self) -> Option<&std::path::Path> {
        None
    }
}

struct FaultyLauncher {
    terminals_sequence: Vec<Result<Vec<TerminalInfo>>>,
    list_calls: AtomicUsize,
    fail_tab_naming: bool,
}

impl FaultyLauncher {
    fn new(terminals_sequence: Vec<Result<Vec<TerminalInfo>>>) -> Self {
        Self { terminals_sequence, list_calls: AtomicUsize::new(0), fail_tab_naming: false }
    }

    fn failing_tab_naming(self) -> Self {
        Self { fail_tab_naming: true, ..self }
    }
}

impl HarnessLauncher for FaultyLauncher {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        let idx = self.list_calls.fetch_add(1, Ordering::Relaxed);
        match self.terminals_sequence.get(idx).or_else(|| self.terminals_sequence.last()) {
            Some(Ok(terminals)) => Ok(terminals.clone()),
            Some(Err(err)) => Err(Error::Io(std::io::Error::other(err.to_string()))),
            None => Ok(Vec::new()),
        }
    }

    fn launch(&self, _spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        Ok(LaunchOutcome::Launched { terminal_address: "t1".to_owned(), tab: TabNaming::Named })
    }

    fn launch_demiurge(&self, _spec: &DemiurgeLaunchSpec) -> Result<LaunchOutcome> {
        Ok(LaunchOutcome::Launched { terminal_address: "t-demiurge".to_owned(), tab: TabNaming::Named })
    }

    fn send(&self, _address: &str, _text: &str) -> Result<()> {
        Ok(())
    }

    fn kill_and_remove(&self, _address: &str) -> Result<()> {
        Ok(())
    }

    fn name_pending_tabs(&self, _terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        if self.fail_tab_naming {
            return Err(Error::Config("invalid `herdr-app ls` output".to_owned()));
        }
        Ok(Vec::new())
    }
}

struct FaultyLedger {
    inner: SqliteLedger,
    fail_mirror_loads: AtomicUsize,
    cooldown_calls: AtomicUsize,
    fail_cooldown_on_call: Option<usize>,
}

impl FaultyLedger {
    fn new(inner: SqliteLedger, fail_mirror_loads: usize, fail_cooldown_on_call: Option<usize>) -> Self {
        Self {
            inner,
            fail_mirror_loads: AtomicUsize::new(fail_mirror_loads),
            cooldown_calls: AtomicUsize::new(0),
            fail_cooldown_on_call,
        }
    }
}

impl LedgerStore for FaultyLedger {
    fn record_triage_verdict(&self, record: &TriageVerdictRecord) -> Result<()> {
        self.inner.record_triage_verdict(record)
    }
    fn record_fingerprint(&self, repo: &RepoId, issue: &IssueId, fingerprint: &Fingerprint) -> Result<Fingerprint> {
        self.inner.record_fingerprint(repo, issue, fingerprint)
    }
    fn fingerprints(&self, repo: &RepoId, tracker: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>> {
        self.inner.fingerprints(repo, tracker)
    }
    fn record_override(&self, record: &OverrideRecord) -> Result<()> {
        self.inner.record_override(record)
    }
    fn held_classifiers_for_sha(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<String>> {
        self.inner.held_classifiers_for_sha(repo, pr_number, head_sha)
    }
    fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
        self.inner.classifier_override_stats()
    }
    fn record_run_start(&self, record: &RunRecord) -> Result<()> {
        self.inner.record_run_start(record)
    }
    fn record_spec_submission(&self, submission: &SpecSubmission) -> Result<()> {
        self.inner.record_spec_submission(submission)
    }
    fn spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        self.inner.spec_submitted(repo, issue, episode)
    }
    fn record_resolution(&self, resolution: &Resolution) -> Result<()> {
        self.inner.record_resolution(resolution)
    }
    fn resolution_on_branch(&self, repo: &RepoId, branch: &str, tracker: TrackerKind) -> Result<Option<Resolution>> {
        self.inner.resolution_on_branch(repo, branch, tracker)
    }
    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool> {
        let call = self.cooldown_calls.fetch_add(1, Ordering::Relaxed) + 1;
        if self.fail_cooldown_on_call == Some(call) {
            return Err(Error::Database("cooldown table locked".to_owned()));
        }
        self.inner.is_harness_in_cooldown(harness, now_epoch_secs)
    }
    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64, reason: &str) -> Result<()> {
        self.inner.set_harness_cooldown(harness, until_epoch_secs, reason)
    }
    fn ci_repair_attempts(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<u32> {
        self.inner.ci_repair_attempts(repo, pr_number, head_sha)
    }
    fn record_ci_repair_attempt(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        workflow_name: &str,
        failed_at: &str,
    ) -> Result<u32> {
        self.inner.record_ci_repair_attempt(repo, pr_number, head_sha, workflow_name, failed_at)
    }
    fn handed_over_verdict(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<StatusVerdict>> {
        self.inner.handed_over_verdict(repo, pr_number, head_sha)
    }
    fn record_handed_over_verdict(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        verdict: &StatusVerdict,
    ) -> Result<()> {
        self.inner.record_handed_over_verdict(repo, pr_number, head_sha, verdict)
    }
    fn is_effect_applied(&self, key: &EffectKey) -> Result<bool> {
        self.inner.is_effect_applied(key)
    }
    fn record_effect(&self, key: &EffectKey, applied_at: u64) -> Result<()> {
        self.inner.record_effect(key, applied_at)
    }
    fn count_effects(&self, kind: &str, subject: &str) -> Result<u64> {
        self.inner.count_effects(kind, subject)
    }
    fn applied_effects(&self, kind: &str, subject: &str) -> Result<Vec<AppliedEffect>> {
        self.inner.applied_effects(kind, subject)
    }
    fn effects_of_kind(&self, kind: &str) -> Result<Vec<RecordedEffect>> {
        self.inner.effects_of_kind(kind)
    }
    fn open_pull_request_on_branch(&self, repo: &RepoId, branch: &str) -> Result<Option<u64>> {
        self.inner.open_pull_request_on_branch(repo, branch)
    }
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        self.inner.load_agent_activity()
    }
    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()> {
        self.inner.save_agent_activity(marks)
    }
    fn load_project_mirror(&self, repo: &RepoId) -> Result<ProjectMirrorState> {
        if self.fail_mirror_loads.load(Ordering::Relaxed) > 0 {
            self.fail_mirror_loads.fetch_sub(1, Ordering::Relaxed);
            return Err(Error::Database("mirror db busy".to_owned()));
        }
        self.inner.load_project_mirror(repo)
    }
    fn save_project_mirror(&self, repo: &RepoId, state: &ProjectMirrorState) -> Result<()> {
        self.inner.save_project_mirror(repo, state)
    }
    fn record_stacked_base(&self, repo: &RepoId, pr_number: u64, base_ref: &str, recorded_at: u64) -> Result<()> {
        self.inner.record_stacked_base(repo, pr_number, base_ref, recorded_at)
    }
    fn stacked_bases(&self, repo: &RepoId) -> Result<Vec<StackedBase>> {
        self.inner.stacked_bases(repo)
    }
    fn replace_held_messages(&self, repo: &str, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()> {
        self.inner.replace_held_messages(repo, held, at_epoch_secs)
    }
    fn held_messages(&self, repo: &str) -> Result<Vec<(HeldMessage, u64)>> {
        self.inner.held_messages(repo)
    }
    fn record_branch_update(&self, repo: &RepoId, update: &BranchUpdate) -> Result<()> {
        self.inner.record_branch_update(repo, update)
    }
    fn latest_branch_updates(&self, repo: &RepoId) -> Result<Vec<BranchUpdate>> {
        self.inner.latest_branch_updates(repo)
    }
    fn upsert_snag(&self, fingerprint: &str, input: &SnagInput) -> Result<SnagRecord> {
        self.inner.upsert_snag(fingerprint, input)
    }
    fn link_snag_issue(&self, fingerprint: &str, issue_number: u64) -> Result<()> {
        self.inner.link_snag_issue(fingerprint, issue_number)
    }
    fn list_recent_snags(&self, limit: usize) -> Result<Vec<SnagRecord>> {
        self.inner.list_recent_snags(limit)
    }
    fn last_digest_cursor(&self) -> Result<Option<String>> {
        self.inner.last_digest_cursor()
    }
    fn record_digest_sent(&self, sent_at: &str, cursor_at: &str) -> Result<()> {
        self.inner.record_digest_sent(sent_at, cursor_at)
    }
    fn digest_snapshot(&self, since_iso: Option<&str>) -> Result<DigestSnapshot> {
        self.inner.digest_snapshot(since_iso)
    }
    fn record_decision(&self, decision: &NewDecision) -> Result<u64> {
        self.inner.record_decision(decision)
    }
    fn get_decision(&self, id: u64) -> Result<Option<DecisionRecord>> {
        self.inner.get_decision(id)
    }
    fn list_decisions(&self, filter: DecisionFilter) -> Result<Vec<DecisionRecord>> {
        self.inner.list_decisions(filter)
    }
    fn pending_decisions_count(&self, repo: &RepoId, issue: &IssueId) -> Result<u64> {
        self.inner.pending_decisions_count(repo, issue)
    }
    fn record_decision_answer(
        &self,
        id: u64,
        answer: &str,
        answered_at_epoch_secs: u64,
        delivery: DeliveryStatus,
    ) -> Result<()> {
        self.inner.record_decision_answer(id, answer, answered_at_epoch_secs, delivery)
    }
    fn set_decision_delivery(&self, id: u64, delivery: DeliveryStatus) -> Result<()> {
        self.inner.set_decision_delivery(id, delivery)
    }
    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool> {
        self.inner.is_model_in_cooldown(harness, model, now_epoch_secs)
    }
    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64, reason: &str) -> Result<()> {
        self.inner.set_model_cooldown(harness, model, until_epoch_secs, reason)
    }
    fn record_spec_review(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        episode: u64,
        outcome: SpecReviewOutcome,
        reviewed_at_epoch_secs: u64,
    ) -> Result<()> {
        self.inner.record_spec_review(repo, issue, episode, outcome, reviewed_at_epoch_secs)
    }
    fn spec_reviewed(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        self.inner.spec_reviewed(repo, issue, episode)
    }
    fn record_decision_notification(&self, record: &DecisionNotificationRecord) -> Result<()> {
        self.inner.record_decision_notification(record)
    }
    fn list_decision_notifications(&self, channel: &str) -> Result<Vec<DecisionNotificationRecord>> {
        self.inner.list_decision_notifications(channel)
    }
    fn notification_cursor(&self, channel: &str, external_channel_id: &str) -> Result<Option<String>> {
        self.inner.notification_cursor(channel, external_channel_id)
    }
    fn set_notification_cursor(&self, channel: &str, external_channel_id: &str, cursor: &str) -> Result<()> {
        self.inner.set_notification_cursor(channel, external_channel_id, cursor)
    }
}

struct ToggleEmailSender {
    fail: Arc<AtomicBool>,
    sent: Arc<Mutex<Vec<DigestEmail>>>,
}

impl EmailSender for ToggleEmailSender {
    fn send(&self, email: &DigestEmail) -> Result<()> {
        if self.fail.load(Ordering::Relaxed) {
            return Err(Error::Http("resend 503".to_owned()));
        }
        self.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(email.clone());
        Ok(())
    }
}

/// Records the fingerprint egregore minted for issue `number` of `repo` and marks `worktree` with it, as egregore
/// leaves the work it claimed.
fn fingerprint_work(ledger: &SqliteLedger, repo: &str, number: u64, worktree: &std::path::Path) -> Result<Fingerprint> {
    let (repo, issue) = (RepoId::parse(repo)?, IssueId::GitHub(number));
    let fingerprint = Fingerprint::mint(&repo, &issue, &format!("Issue #{number}"));
    ledger.record_fingerprint(&repo, &issue, &fingerprint)?;
    LocalWorktreeManager.write_fingerprint(worktree, &fingerprint)?;
    Ok(fingerprint)
}

/// Labels of an agent terminal the daemon launched on `claude` for the work carrying `fingerprint`.
fn agent_labels(fingerprint: &Fingerprint) -> serde_json::Value {
    serde_json::json!({ (HARNESS_LABEL): "claude", (FINGERPRINT_LABEL): fingerprint.as_str() })
}

#[test]
fn loop_mode_isolates_mirror_and_verdict_handover_failures_per_project() {
    let (_bare_bad, work_bad) = setup_repo("resilience-bad").expect("bad repo");
    let (_bare_good, work_good) = setup_repo("resilience-good").expect("good repo");
    let wt_bad = std::fs::canonicalize(&work_bad.path).expect("canon").join(".agents/worktrees/pr-106");
    work_bad.git(&["worktree", "add", "--quiet", "-b", "egregore/106", &wt_bad.display().to_string()]).expect("wt bad");
    let wt_good = std::fs::canonicalize(&work_good.path).expect("canon").join(".agents/worktrees/pr-200");
    work_good
        .git(&["worktree", "add", "--quiet", "-b", "egregore/200", &wt_good.display().to_string()])
        .expect("wt good");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let bad_fingerprint = fingerprint_work(&ledger, "acme/bad", 106, &wt_bad).expect("bad fingerprint");
    let good_fingerprint = fingerprint_work(&ledger, "acme/good", 200, &wt_good).expect("good fingerprint");
    let (bad_body, good_body) = (bad_fingerprint.marker(), good_fingerprint.marker());

    let terminals_json = serde_json::json!({
        "terminals": [
            { "address": "t-bad", "cwd": wt_bad, "status": "done", "labels": agent_labels(&bad_fingerprint) },
            { "address": "t-good", "cwd": wt_good, "status": "done", "labels": agent_labels(&good_fingerprint) }
        ]
    })
    .to_string();
    std::fs::write(work_good.path.join("terminals.json"), terminals_json).expect("terminals");
    let dir = work_good.path.display();
    create_executable_script(
        &work_good.path,
        "fake_hc.sh",
        &format!(
            "#!/usr/bin/env sh\nset -eu\ncmd=$1\nshift\ncase \"$cmd\" in\n  ls) cat '{dir}/terminals.json' ;;\n  get) \
             echo '{{\"address\":\"t-new\",\"parent\":null,\"status\":{{\"state\":\"working\",\"msg\":\"go\"}},\"labels\":{{}}}}' ;;\n  \
             send) printf '%s\\n' \"$*\" >> '{dir}/sends.log' ;;\n  run) printf '%s\\n' \"$*\" >> '{dir}/runs.log' ;;\n  \
             kill|rm) exit 0 ;;\nesac\n"
        ),
    )
    .expect("fake hc");

    let server = MockServer::github(move |req| {
        if let Some(reply) = support::github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/bad/actions/runs?branch=main&per_page=20") => (500, "{}".to_owned()),
            ("GET", "/repos/acme/good/actions/runs?branch=main&per_page=20") => green_ci(),
            ("POST", "/graphql") if req.body.contains("issue(number:") => (200, issue_read_response()),
            ("POST", "/graphql") if req.body.contains("pullRequests(") && req.body.contains("\"bad\"") => (
                200,
                serde_json::json!({
                    "data": { "repository": { "pullRequests": { "nodes": [{
                        "number": 106, "title": "Bad PR", "body": bad_body, "headRefOid": "sha-bad",
                        "headRefName": "egregore/106",
                        "baseRefName": "main", "labels": { "nodes": [] }, "commits": { "nodes": [] }
                    }] } } }
                })
                .to_string(),
            ),
            ("POST", "/graphql") if req.body.contains("pullRequests(") && req.body.contains("\"good\"") => (
                200,
                serde_json::json!({
                    "data": { "repository": { "pullRequests": { "nodes": [{
                        "number": 200, "title": "Good PR", "body": good_body, "headRefOid": "sha-good",
                        "headRefName": "egregore/200",
                        "baseRefName": "main", "labels": { "nodes": [] }, "commits": { "nodes": [] }
                    }] } } }
                })
                .to_string(),
            ),
            ("GET", "/repos/acme/bad/commits/sha-bad/statuses?per_page=100") => (500, "{}".to_owned()),
            ("GET", "/repos/acme/good/commits/sha-good/statuses?per_page=100") => (
                200,
                serde_json::json!([{
                    "context": "Review triage",
                    "state": "success",
                    "description": "Passed",
                    "target_url": "",
                    "creator": { "login": "github-actions[bot]" },
                    "created_at": "2026-12-04T00:00:00Z"
                }])
                .to_string(),
            ),
            ("POST", "/graphql") if req.body.contains("repo:acme/good ") => (
                200,
                serde_json::json!({
                    "data": { "search": { "nodes": [{
                        "number": 5, "title": "Ready good", "createdAt": "2026-12-02T00:00:00Z",
                        "issueType": { "name": "Feature" },
                        "status": { "name": "Todo" },
                        "labels": { "nodes": [{ "name": "p1" }] },
                        "blockedBy": { "nodes": [] }
                    }] } }
                })
                .to_string(),
            ),
            ("POST", "/graphql") => (200, r#"{"data":{"search":{"nodes":[]}}}"#.to_owned()),
            ("GET", p)
                if p.contains("/pulls?state=closed")
                    || p.contains("/issues?state=closed")
                    || p.contains("/issues/comments") =>
            {
                (200, "[]".to_owned())
            }
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("mock");

    let cfg = DaemonConfig::parse(&format!(
        "[harnesses.claude]\ndaytime_slots = 4\nnighttime_slots = 4\n\n\
         [projects.\"acme/bad\"]\npath = \"{}\"\n\n\
         [projects.\"acme/good\"]\npath = \"{}\"\n",
        work_bad.path.display(),
        work_good.path.display()
    ))
    .expect("cfg");
    let bad_repo = RepoId::parse("acme/bad").expect("repo");
    let good_repo = RepoId::parse("acme/good").expect("repo");
    let bad_adapter =
        GitHubAdapter::with_urls(bad_repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let good_adapter =
        GitHubAdapter::with_urls(good_repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let projects = [
        ProjectHandle {
            repo: bad_repo.clone(),
            path: work_bad.path.clone(),
            config: ProjectConfig::load_from_repo(&work_bad.path).expect("cfg"),
            tracker: &bad_adapter,
            forge: &bad_adapter,
        },
        ProjectHandle {
            repo: good_repo.clone(),
            path: work_good.path.clone(),
            config: ProjectConfig::load_from_repo(&work_good.path).expect("cfg"),
            tracker: &good_adapter,
            forge: &good_adapter,
        },
    ];

    let wt_mgr = LocalWorktreeManager;
    let launcher = HerdrAdapter::with_bin(
        work_good.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let log = daemon_log_in(&work_good.path).expect("log");
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let mut inhibitor = FakeInhibitor::idle();

    let stderr = run_passes(&cfg, &projects, &deps, &mut inhibitor, 1, |_| {}, || None);

    assert!(stderr.is_empty());
    let messages = logged_messages(&work_good.path).expect("daemon log");
    let sends = std::fs::read_to_string(work_good.path.join("sends.log")).expect("sends log");
    assert!(sends.contains("t-good Review triage on acme/good pull request #200"), "{sends}");
    let runs = std::fs::read_to_string(work_good.path.join("runs.log")).expect("runs log");
    assert!(runs.contains("egregore.issue=#5"), "{runs}");
    assert_eq!(ledger.load_project_mirror(&bad_repo).expect("bad mirror").comments_cursor, None);
    assert!(ledger.load_project_mirror(&good_repo).expect("good mirror").comments_cursor.is_some());

    assert!(
        messages.iter().any(|m| m.starts_with("Skipping acme/bad (read default branch CI) this pass:")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m
                .starts_with("Skipping verdict handover for acme/bad this pass: read review triage status failed:")),
        "{messages:?}"
    );
    assert!(messages.iter().any(|m| m.starts_with("Pass complete in ")), "{messages:?}");
}

#[test]
fn loop_survives_global_pass_failure_reconciles_sleep_inhibitor_and_runs_next_pass() {
    let (_bare, work) = setup_repo("global-failure").expect("repo");
    let server = MockServer::github(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => green_ci(),
        ("POST", "/graphql") if req.body.contains("issue(number:") => (200, issue_read_response()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, r#"{"data":{"repository":{"pullRequests":{"nodes":[]}}}}"#.to_owned())
        }
        ("POST", "/graphql") => (200, r#"{"data":{"search":{"nodes":[]}}}"#.to_owned()),
        ("GET", p)
            if p.contains("/pulls?state=closed")
                || p.contains("/issues?state=closed")
                || p.contains("/issues/comments") =>
        {
            (200, "[]".to_owned())
        }
        _ => (404, "{}".to_owned()),
    })
    .expect("mock");
    let cfg =
        DaemonConfig::parse(&format!("[projects.\"acme/app\"]\npath = \"{}\"\n", work.path.display())).expect("cfg");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let projects = [ProjectHandle {
        repo,
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let wt_mgr = LocalWorktreeManager;

    let ledger_release = FaultyLedger::new(SqliteLedger::open_in_memory().expect("ledger"), 1, None);
    let launcher_idle = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let log_release = RecordingLog::new();
    let deps_release = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_idle,
        ledger: &ledger_release,
        log: &log_release,
        decision_model: &|_| Ok(None),
    };
    let mut inhibitor_release = FakeInhibitor::held();
    let mut sleeps = Vec::new();
    run_passes(&cfg, &projects, &deps_release, &mut inhibitor_release, 2, |d| sleeps.push(d), || None);
    assert!(!inhibitor_release.is_active(), "released on 0 active terminals after pass 1 failure");
    assert_eq!(sleeps, vec![Duration::from_secs(300)]);
    let msgs = log_release.messages();
    assert!(msgs.iter().any(|m| m.starts_with("load mirror state failed")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("Pass failed in ") && m.contains("Next pass by <")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("Pass complete in ")), "{msgs:?}");

    let ledger_hold = FaultyLedger::new(SqliteLedger::open_in_memory().expect("ledger"), 1, None);
    let launcher_busy = FaultyLauncher::new(vec![Ok(vec![active_terminal()])]);
    let log_hold = RecordingLog::new();
    let deps_hold = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_busy,
        ledger: &ledger_hold,
        log: &log_hold,
        decision_model: &|_| Ok(None),
    };
    let mut inhibitor_hold = FakeInhibitor::idle();
    run_passes(&cfg, &projects, &deps_hold, &mut inhibitor_hold, 1, |_| {}, || None);
    assert!(inhibitor_hold.is_active(), "holds inhibitor when active terminals remain");

    let ledger_ok = SqliteLedger::open_in_memory().expect("ledger");
    let launcher_flaky = FaultyLauncher::new(vec![Err(Error::Io(std::io::Error::other("hc down"))), Ok(Vec::new())]);
    let log_flaky = RecordingLog::new();
    let deps_flaky = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_flaky,
        ledger: &ledger_ok,
        log: &log_flaky,
        decision_model: &|_| Ok(None),
    };
    let mut inhibitor_unchanged = FakeInhibitor::held();
    run_passes(&cfg, &[], &deps_flaky, &mut inhibitor_unchanged, 2, |_| {}, || None);
    assert!(!inhibitor_unchanged.is_active(), "pass 2 released inhibitor once hc recovered");
    // Pass 1 fails list_terminals once and skips recovery re-query; pass 2 calls it once and recovers.
    assert_eq!(launcher_flaky.list_calls.load(Ordering::Relaxed), 2);
    let flaky_msgs = log_flaky.messages();
    assert_eq!(flaky_msgs.iter().filter(|m| m.starts_with("list terminals failed:")).count(), 1, "{flaky_msgs:?}");
    assert!(flaky_msgs.iter().any(|m| m.starts_with("Pass failed in ")), "{flaky_msgs:?}");
    assert!(flaky_msgs.iter().any(|m| m.starts_with("Pass complete in ")), "{flaky_msgs:?}");
}

#[test]
fn loop_survives_digest_and_inhibitor_failures_and_retries_digest_next_pass() {
    let cfg = DaemonConfig::parse("[digest]\nenabled = true\nhour = 8\nto = \"dev@example.com\"\n").expect("cfg");
    let wt_mgr = LocalWorktreeManager;
    let launcher = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = RecordingLog::new();
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };

    let mut inhibitor = FakeInhibitor::failing();
    let fail_send = Arc::new(AtomicBool::new(true));
    let sent = Arc::new(Mutex::new(Vec::new()));
    assert_eq!(regina_hour(1_796_652_000), 8);

    let stderr = run_passes(
        &cfg,
        &[],
        &deps,
        &mut inhibitor,
        2,
        |_| fail_send.store(false, Ordering::Relaxed),
        || {
            Some(DigestDelivery {
                sender: Box::new(ToggleEmailSender { fail: Arc::clone(&fail_send), sent: Arc::clone(&sent) }),
                to: "dev@example.com".to_owned(),
                from: "egregore@resend.dev".to_owned(),
            })
        },
    );

    assert!(stderr.is_empty());
    let msgs = log.messages();
    assert!(msgs.iter().any(|m| m.starts_with("hold sleep inhibitor failed:")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("send digest failed:")), "{msgs:?}");
    assert_eq!(msgs.iter().filter(|m| m.starts_with("Pass complete in ")).count(), 2, "{msgs:?}");
    assert_eq!(sent.lock().expect("lock").len(), 1);
    assert_eq!(ledger.last_digest_cursor().expect("cursor").as_deref(), Some("2026-12-07T14:00:00Z"));
}

#[test]
fn send_due_digest_skips_connect_when_not_due_and_retries_after_send_failure() {
    let disabled = DaemonConfig::parse("[digest]\nenabled = false\nhour = 8\n").expect("cfg");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let connect_called = Cell::new(false);
    let res = send_due_digest(&disabled, &ledger, 8, 1_796_601_600, || {
        connect_called.set(true);
        None
    })
    .expect("disabled");
    assert!(res.is_none());
    assert!(!connect_called.get());

    let enabled = DaemonConfig::parse("[digest]\nenabled = true\nhour = 8\n").expect("cfg");
    assert!(
        send_due_digest(&enabled, &ledger, 9, 1_796_601_600, || {
            connect_called.set(true);
            None
        })
        .expect("wrong hour")
        .is_none()
    );
    assert!(!connect_called.get());

    assert!(
        send_due_digest(&enabled, &ledger, 8, 1_796_601_600, || {
            connect_called.set(true);
            None
        })
        .expect("no creds")
        .is_none()
    );
    assert!(connect_called.get());

    let fail = Arc::new(AtomicBool::new(true));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let make_delivery = || {
        Some(DigestDelivery {
            sender: Box::new(ToggleEmailSender { fail: Arc::clone(&fail), sent: Arc::clone(&sent) }),
            to: "dev@example.com".to_owned(),
            from: "egregore@resend.dev".to_owned(),
        })
    };

    let err = send_due_digest(&enabled, &ledger, 8, 1_796_601_600, make_delivery).expect_err("send fails");
    assert!(err.to_string().contains("resend 503"), "{err}");
    assert_eq!(ledger.last_digest_cursor().expect("cursor"), None);

    fail.store(false, Ordering::Relaxed);
    let delivered =
        send_due_digest(&enabled, &ledger, 8, 1_796_601_660, make_delivery).expect("retry succeeds").expect("email");
    assert_eq!(delivered.to, "dev@example.com");
    assert_eq!(ledger.last_digest_cursor().expect("cursor").as_deref(), Some("2026-12-07T00:01:00Z"));

    let reconnect = Cell::new(false);
    assert!(
        send_due_digest(&enabled, &ledger, 8, 1_796_601_720, || {
            reconnect.set(true);
            None
        })
        .expect("already sent today")
        .is_none()
    );
    assert!(!reconnect.get());
}

#[test]
fn loop_logs_failed_wait_step_and_keeps_waiting() {
    // Setup
    let wt_mgr = LocalWorktreeManager;
    let cfg_harness = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n").expect("cfg");
    // Call 1 runs during observe_world; call 2 fails inside wait_for_next_pass before any sleep.
    let ledger_bad_wait = FaultyLedger::new(SqliteLedger::open_in_memory().expect("ledger"), 0, Some(2));
    let launcher_idle = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let log_1 = RecordingLog::new();
    let deps_1 = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_idle,
        ledger: &ledger_bad_wait,
        log: &log_1,
        decision_model: &|_| Ok(None),
    };
    let mut inhibitor_1 = FakeInhibitor::idle();
    let mut sleeps_1 = Vec::new();
    let cfg_plain = DaemonConfig::parse("").expect("cfg");
    let ledger_ok = SqliteLedger::open_in_memory().expect("ledger");
    let launcher_wait_fail = FaultyLauncher::new(vec![
        Ok(vec![active_terminal()]),
        Err(Error::Io(std::io::Error::other("hc vanished during wait"))),
        Ok(Vec::new()),
    ]);
    let log_2 = RecordingLog::new();
    let deps_2 = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_wait_fail,
        ledger: &ledger_ok,
        log: &log_2,
        decision_model: &|_| Ok(None),
    };
    let mut inhibitor_2 = FakeInhibitor::idle();
    let mut sleeps_2 = Vec::new();

    // Execute
    run_passes(&cfg_harness, &[], &deps_1, &mut inhibitor_1, 2, |d| sleeps_1.push(d), || None);
    run_passes(&cfg_plain, &[], &deps_2, &mut inhibitor_2, 2, |d| sleeps_2.push(d), || None);

    // Assert
    let msgs_1 = log_1.messages();
    let msgs_2 = log_2.messages();
    assert_eq!(sleeps_1, vec![Duration::from_secs(300)]);
    assert!(msgs_1.iter().any(|m| m.starts_with("wait for next pass: read harness cooldown failed:")), "{msgs_1:?}");
    assert_eq!(sleeps_2, vec![Duration::from_secs(30), Duration::from_secs(30)]);
    assert!(
        msgs_2.iter().any(|m| m.starts_with("wait for next pass: list terminals failed:") && m.contains("hc vanished")),
        "{msgs_2:?}"
    );
    assert!(!msgs_1.iter().chain(&msgs_2).any(|m| m.starts_with("wait for next pass failed:")));
}

#[test]
fn wait_for_next_pass_reports_failed_inhibitor_and_still_wakes_on_slot_freed() {
    // Setup
    let cfg = DaemonConfig::parse("").expect("cfg");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let launcher = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let mut inhibitor = FakeInhibitor::failing();
    let mut sleeps = Vec::new();
    let mut failures = Vec::new();

    // Execute
    let wake = wait_for_next_pass(
        &cfg,
        &launcher,
        &ledger,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 1,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || 1_000,
            sleep_fn: |d| sleeps.push(d),
            on_step_failure: |call, _err: &Error| failures.push(call),
        },
    );

    // Assert
    assert_eq!(wake, WakeReason::SlotFreed);
    assert_eq!(sleeps, vec![Duration::from_secs(30)]);
    assert_eq!(failures, vec!["wait for next pass: hold sleep inhibitor"]);
}

#[test]
fn wait_for_next_pass_counts_unreadable_cooldown_as_cooling_and_wakes_when_it_ends() {
    // Setup
    let cfg = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n").expect("cfg");
    // Call 1 is the read before the wait; call 2, on the first poll, fails.
    let ledger = FaultyLedger::new(SqliteLedger::open_in_memory().expect("ledger"), 0, Some(2));
    ledger.set_harness_cooldown("claude", 1_045, "429").expect("set cooldown");
    let launcher = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let mut inhibitor = FakeInhibitor::idle();
    let now_secs = AtomicU64::new(1_000);
    let mut sleeps = Vec::new();
    let mut failures = Vec::new();

    // Execute
    let wake = wait_for_next_pass(
        &cfg,
        &launcher,
        &ledger,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 0,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || now_secs.load(Ordering::Relaxed),
            sleep_fn: |d: Duration| {
                sleeps.push(d);
                now_secs.fetch_add(d.as_secs(), Ordering::Relaxed);
            },
            on_step_failure: |call, _err: &Error| failures.push(call),
        },
    );

    // Assert
    assert_eq!(wake, WakeReason::CooldownExpired);
    assert_eq!(sleeps, vec![Duration::from_secs(30), Duration::from_secs(30)]);
    assert_eq!(failures, vec!["wait for next pass: read harness cooldown"]);
}

#[test]
fn loop_reports_daemon_log_failure_to_stderr_and_keeps_running() {
    let cfg = DaemonConfig::parse("").expect("cfg");
    let wt_mgr = LocalWorktreeManager;
    let launcher = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = RecordingLog::failing_first_pass(2);
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let mut inhibitor = FakeInhibitor::idle();

    let stderr = run_passes(&cfg, &[], &deps, &mut inhibitor, 2, |_| {}, || None);

    let stderr_text = String::from_utf8_lossy(&stderr);
    assert!(stderr_text.contains("Daemon log write failed:"), "{stderr_text}");
    let msgs = log.messages();
    assert!(msgs.iter().any(|m| m.starts_with("Pass started")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("Pass complete in ")), "{msgs:?}");
}

#[test]
fn a_failed_tab_naming_is_logged_without_failing_the_pass_or_skipping_the_digest() {
    let cfg = DaemonConfig::parse("[digest]\nenabled = true\nhour = 8\nto = \"dev@example.com\"\n").expect("cfg");
    let wt_mgr = LocalWorktreeManager;
    let launcher = FaultyLauncher::new(vec![Ok(Vec::new())]).failing_tab_naming();
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let mut inhibitor = FakeInhibitor::idle();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let digest = || {
        Some(DigestDelivery {
            sender: Box::new(ToggleEmailSender { fail: Arc::new(AtomicBool::new(false)), sent: Arc::clone(&sent) }),
            to: "dev@example.com".to_owned(),
            from: "egregore@resend.dev".to_owned(),
        })
    };
    let once_log = RecordingLog::new();
    let once_deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        log: &once_log,
        decision_model: &|_| Ok(None),
    };

    run_once(&cfg, &[], &once_deps, &mut inhibitor, || 1_796_652_000, digest).expect("once pass succeeds");

    let once_msgs = once_log.messages();
    assert!(
        once_msgs.contains(&"name Herdr tabs failed: Configuration error: invalid `herdr-app ls` output".to_owned()),
        "{once_msgs:?}"
    );
    assert!(once_msgs.iter().any(|m| m.starts_with("Pass complete in ")), "{once_msgs:?}");
    assert_eq!(sent.lock().expect("lock").len(), 1, "the digest still goes out");

    let loop_log = RecordingLog::new();
    let loop_deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        log: &loop_log,
        decision_model: &|_| Ok(None),
    };

    let stderr = run_passes(&cfg, &[], &loop_deps, &mut inhibitor, 1, |_| {}, || None);

    assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
    let loop_msgs = loop_log.messages();
    assert!(loop_msgs.iter().any(|m| m.starts_with("name Herdr tabs failed: ")), "{loop_msgs:?}");
    assert!(loop_msgs.iter().any(|m| m.starts_with("Pass complete in ")), "{loop_msgs:?}");
}

#[test]
fn once_mode_exits_non_zero_on_pass_or_digest_failure() {
    let cfg = DaemonConfig::parse("[digest]\nenabled = true\nhour = 8\nto = \"dev@example.com\"\n").expect("cfg");
    let wt_mgr = LocalWorktreeManager;
    let launcher = FaultyLauncher::new(vec![Err(Error::Io(std::io::Error::other("hc missing")))]);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = RecordingLog::new();
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let mut inhibitor = FakeInhibitor::idle();

    let err = run_once(&cfg, &[], &deps, &mut inhibitor, || 1_796_652_000, || None).expect_err("once fails on pass");
    assert!(err.to_string().contains("hc missing"), "{err}");
    let msgs = log.messages();
    assert!(msgs.iter().any(|m| m == "Pass failed in 0s. Stopping."), "{msgs:?}");

    let launcher_ok = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let log_digest = RecordingLog::new();
    let deps_digest = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_ok,
        ledger: &ledger,
        log: &log_digest,
        decision_model: &|_| Ok(None),
    };
    let fail_send = Arc::new(AtomicBool::new(true));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let err_digest = run_once(
        &cfg,
        &[],
        &deps_digest,
        &mut inhibitor,
        || 1_796_652_000,
        || {
            Some(DigestDelivery {
                sender: Box::new(ToggleEmailSender { fail: Arc::clone(&fail_send), sent: Arc::clone(&sent) }),
                to: "dev@example.com".to_owned(),
                from: "egregore@resend.dev".to_owned(),
            })
        },
    )
    .expect_err("once fails on digest");
    assert!(err_digest.to_string().contains("resend 503"), "{err_digest}");
    let digest_msgs = log_digest.messages();
    assert!(digest_msgs.iter().any(|m| m.starts_with("send digest failed:")), "{digest_msgs:?}");
    assert!(digest_msgs.iter().any(|m| m == "Pass failed in 0s. Stopping."), "{digest_msgs:?}");
}
