//! In-memory ports that let this crate's tests run daemon passes and rests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    ActivityMark, AeonLaunchSpec, AgentLaunchSpec, AgentReadings, AgentSession, BlockingRequest, BoardStore, Checkout,
    CommitMessage, Cooldown, GuardedFiles, HarnessLauncher, HeldMessage, HoldPost, IssueAnswer, IssueId, IssueQuestion,
    KeepAwake, LaunchOutcome, Letter, LintHold, Mention, MirrorStore, NamedTab, NewStoredSpec, OpenIssueQuestion,
    OpenRequest, ProjectMirrorState, RepoId, ReviewAnswer, ReviewInquiry, SleepInhibitor, SpecOnBoard, SpecReview,
    SpecRuling, SpecStore, StallAnswer, StallQuestion, StoredSpec, SwarmRuntimeState, TerminalInfo, WorktreeManager,
};

use super::{ControllerOptions, DaemonDeps};

/// Locks `value`, failing the test if another thread panicked while holding it.
pub(crate) fn locked<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().expect("fake's lock")
}

/// Every port a pass needs.
pub(crate) struct Fakes {
    pub(crate) ledger: SqliteLedger,
    pub(crate) swarm: FakeSwarm,
    pub(crate) launcher: CountingLauncher,
    pub(crate) log: CaptureLog,
}

impl Default for Fakes {
    fn default() -> Self {
        Self {
            ledger: SqliteLedger::open_in_memory().expect("ledger"),
            swarm: FakeSwarm::default(),
            launcher: CountingLauncher::default(),
            log: CaptureLog::default(),
        }
    }
}

impl Fakes {
    pub(crate) fn deps(&self) -> DaemonDeps<'_> {
        DaemonDeps {
            worktrees: &NoopWorktrees,
            launcher: &self.launcher,
            ledger: &self.ledger,
            runtime_state: &self.swarm,
            mirrors: &self.swarm,
            specs: &TestSpecStore,
            board: &TestSpecStore,
            log: &self.log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        }
    }
}

/// Returns the options of a loop that waits five minutes between passes and checks every 30 seconds.
pub(crate) fn options<N>(now_epoch_secs: N) -> ControllerOptions<N, io::Sink> {
    ControllerOptions {
        interval_override: Some(Duration::from_secs(300)),
        poll_step: Duration::from_secs(30),
        now_epoch_secs,
        stderr: io::sink(),
    }
}

/// Swarm state that keeps cooldowns, the aeon's limit, and the polling stop.
#[derive(Default)]
pub(crate) struct FakeSwarm {
    pub(crate) cooldowns: Mutex<Vec<Cooldown>>,
    pub(crate) aeon_limit: Mutex<Option<(String, u64)>>,
    pub(crate) stop: Mutex<Option<u64>>,
    /// Every activity mark saved, in order. The last save is what loads.
    pub(crate) sampled: Mutex<Vec<ActivityMark>>,
    activity: Mutex<Vec<ActivityMark>>,
}

impl SwarmRuntimeState for FakeSwarm {
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        Ok(locked(&self.activity).clone())
    }
    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()> {
        locked(&self.sampled).extend_from_slice(marks);
        *locked(&self.activity) = marks.to_vec();
        Ok(())
    }
    fn agent_readings(&self) -> Result<AgentReadings> {
        Ok(AgentReadings::default())
    }
    fn replace_held_messages(&self, _: &RepoId, _: &[HeldMessage], _: u64) -> Result<()> {
        Ok(())
    }
    fn held_messages(&self, _: &RepoId) -> Result<Vec<(HeldMessage, u64)>> {
        Ok(Vec::new())
    }
    fn is_harness_in_cooldown(&self, _: &str, _: u64) -> Result<bool> {
        Ok(false)
    }
    fn set_harness_cooldown(&self, harness: &str, until: u64) -> Result<()> {
        locked(&self.cooldowns).push(Cooldown { harness: harness.to_owned(), model: None, until });
        Ok(())
    }
    fn is_model_in_cooldown(&self, _: &str, _: &str, _: u64) -> Result<bool> {
        Ok(false)
    }
    fn set_model_cooldown(&self, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
    fn cooldowns(&self, now: u64) -> Result<Vec<Cooldown>> {
        Ok(locked(&self.cooldowns).iter().filter(|cooldown| cooldown.until > now).cloned().collect())
    }
    fn end_cooldowns(&self, harness: &str, ended_at: u64) -> Result<Vec<Cooldown>> {
        let of_harness = |cooldown: &mut Cooldown| cooldown.harness == harness;
        let mut ended: Vec<_> = locked(&self.cooldowns).extract_if(.., of_harness).collect();
        ended.retain(|cooldown| cooldown.until > ended_at);
        Ok(ended)
    }
    fn set_cooldown_unless_ended(&self, cooldown: &Cooldown, _: u64) -> Result<bool> {
        locked(&self.cooldowns).push(cooldown.clone());
        Ok(true)
    }
    fn set_aeon_limit(&self, terminal: &str, _: Option<&str>, until: u64) -> Result<()> {
        *locked(&self.aeon_limit) = Some((terminal.to_owned(), until));
        Ok(())
    }
    fn launch_stop(&self, now: u64) -> Result<Option<u64>> {
        Ok(locked(&self.stop).filter(|until| *until > now))
    }
    fn set_launch_stop(&self, until: Option<u64>) -> Result<()> {
        *locked(&self.stop) = until;
        Ok(())
    }
    fn memory_limit_since(&self) -> Result<Option<u64>> {
        Ok(None)
    }
}

impl MirrorStore for FakeSwarm {
    fn load_project_mirror(&self, _: &RepoId) -> Result<ProjectMirrorState> {
        Ok(ProjectMirrorState::default())
    }
    fn save_project_mirror(&self, _: &RepoId, _: &ProjectMirrorState) -> Result<()> {
        Ok(())
    }
    fn open_pull_request_on_branch(&self, _: &RepoId, _: &str) -> Result<Option<u64>> {
        Ok(None)
    }
}

pub(crate) struct NoopWorktrees;
impl WorktreeManager for NoopWorktrees {
    fn list_managed(&self, _: &Path) -> Result<Vec<Checkout>> {
        Ok(Vec::new())
    }
    fn list_checkouts(&self, _: &Path) -> Result<Vec<Checkout>> {
        Ok(Vec::new())
    }
    fn open_or_reuse(&self, _: &Path, _: &str, _: &str, _: &str) -> Result<PathBuf> {
        Err(Error::Config("unused in test".to_owned()))
    }
    fn open_for_pull_request(&self, _: &Path, _: &str, _: &str) -> Result<PathBuf> {
        Err(Error::Config("unused in test".to_owned()))
    }
    fn bring_guarded_files(&self, _: &Path, _: &str, _: &str) -> Result<GuardedFiles> {
        Ok(GuardedFiles::Brought(Vec::new()))
    }
    fn copy_commit(&self, _: &Path, _: &str, _: &str, _: &Path) -> Result<String> {
        Err(Error::Config("unused in test".to_owned()))
    }
    fn review_copies_dir(&self) -> Result<PathBuf> {
        Err(Error::Config("unused in test".to_owned()))
    }
    fn remove_copy(&self, _: &Path) -> Result<()> {
        Ok(())
    }
    fn write_fingerprint(&self, _: &Path, _: &Fingerprint) -> Result<()> {
        Ok(())
    }
    fn read_fingerprint(&self, _: &Path) -> Result<Option<Fingerprint>> {
        Ok(None)
    }
    fn is_dirty(&self, _: &Path) -> Result<bool> {
        Ok(false)
    }
    fn unpushed_commits(&self, _: &Path) -> Result<Vec<CommitMessage>> {
        Ok(Vec::new())
    }
    fn has_commits_beyond(&self, _: &Path, _: &str) -> Result<bool> {
        Ok(false)
    }
    fn tear_down(&self, _: &Path, _: &[String]) -> Result<()> {
        Ok(())
    }
    fn remove_worktree(&self, _: &Path, _: &Path, _: &str) -> Result<()> {
        Ok(())
    }
    fn shared_target_dir(&self, repo_path: &Path) -> Result<PathBuf> {
        Ok(repo_path.to_path_buf())
    }
}

#[derive(Default)]
pub(crate) struct CountingLauncher {
    pub(crate) list_calls: AtomicUsize,
    /// What each listing returns in turn. An empty list follows the last.
    pub(crate) terminals: Mutex<VecDeque<Vec<TerminalInfo>>>,
}

impl HarnessLauncher for CountingLauncher {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        self.list_calls.fetch_add(1, Ordering::Relaxed);
        Ok(locked(&self.terminals).pop_front().unwrap_or_default())
    }
    fn launch(&self, _: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        Err(Error::Config("unused in test".to_owned()))
    }
    fn launch_aeon(&self, _: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        Err(Error::Config("unused in test".to_owned()))
    }
    fn send(&self, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
    fn kill_and_remove(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn finished_at(&self, _: &str) -> Result<Option<u64>> {
        Ok(None)
    }
    fn last_message(&self, _: &AgentSession) -> Result<Option<String>> {
        Ok(None)
    }

    fn name_pending_tabs(&self, _: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        Ok(Vec::new())
    }
}

#[derive(Default)]
pub(crate) struct CaptureLog {
    pub(crate) lines: RefCell<Vec<String>>,
}

impl DaemonLog for CaptureLog {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        self.lines.borrow_mut().push(event.notice(&|secs| secs.to_string()).line);
        Ok(())
    }
    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }
}

#[derive(Default)]
pub(crate) struct NoopInhibitor;
impl SleepInhibitor for NoopInhibitor {
    fn acquire(&mut self, _: KeepAwake, _: &str) -> Result<()> {
        Ok(())
    }
    fn release(&mut self) -> Result<()> {
        Ok(())
    }
    fn is_active(&self) -> bool {
        false
    }
}

pub(crate) struct TestSpecStore;
impl SpecStore for TestSpecStore {
    fn save_spec(&self, spec: &NewStoredSpec) -> Result<StoredSpec> {
        Ok(StoredSpec {
            id: "spec-1".to_owned(),
            repo: spec.repo.clone(),
            issue: spec.issue.clone(),
            episode: spec.episode,
            revision: 1,
            commit_sha: spec.commit_sha.clone(),
            author_id: spec.author_id.clone(),
            body: spec.body.clone(),
            created_at: spec.created_at,
        })
    }
    fn latest_spec(&self, _: &RepoId, _: &IssueId, _: Option<u64>) -> Result<Option<StoredSpec>> {
        Ok(None)
    }
    fn spec_submitted(&self, _: &RepoId, _: &IssueId, _: u64) -> Result<bool> {
        Ok(false)
    }
    fn spec_review(&self, _: &StoredSpec) -> Result<SpecReview> {
        Ok(SpecReview::WithAeon)
    }
    fn rule_on_spec(&self, _: &StoredSpec, _: &SpecRuling) -> Result<()> {
        Ok(())
    }
    fn send_spec_to_operator(&self, _: &StoredSpec, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
}

impl BoardStore for TestSpecStore {
    fn open_requests(&self) -> Result<Vec<OpenRequest>> {
        Ok(Vec::new())
    }
    fn letters_to(&self, _: &str) -> Result<Vec<Letter>> {
        Ok(Vec::new())
    }
    fn mentions(&self) -> Result<Vec<Mention>> {
        Ok(Vec::new())
    }
    fn post_mention_notice(&self, _: &str, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
    fn post_lint_hold(&self, _: &LintHold, _: u64) -> Result<HoldPost> {
        Ok(HoldPost::Posted)
    }
    fn record_blocking_requests(&self, _: &[BlockingRequest], _: u64) -> Result<()> {
        Ok(())
    }
    fn ask_about_issue(&self, _: &IssueQuestion, _: u64) -> Result<String> {
        Ok("thr-1".to_owned())
    }
    fn open_issue_questions(&self) -> Result<Vec<OpenIssueQuestion>> {
        Ok(Vec::new())
    }
    fn issue_answer(&self, _: &str) -> Result<IssueAnswer> {
        Ok(IssueAnswer::Withdrawn)
    }
    fn ask_about_stall(&self, _: &StallQuestion, _: u64) -> Result<String> {
        Ok("thr-2".to_owned())
    }
    fn stall_answer(&self, _: &str) -> Result<StallAnswer> {
        Ok(StallAnswer::Unanswered)
    }
    fn ask_about_review(&self, _: &ReviewInquiry, _: u64) -> Result<String> {
        Ok("thr-3".to_owned())
    }
    fn review_answer(&self, _: &str) -> Result<ReviewAnswer> {
        Ok(ReviewAnswer::Unanswered)
    }
    fn withdraw_question(&self, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
    fn specs_on_board(&self) -> Result<Vec<SpecOnBoard>> {
        Ok(Vec::new())
    }
    fn withdraw_spec(&self, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
}
