//! In-memory ports that let this crate's tests run daemon passes and rests.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::effect::{AppliedEffect, EffectKey, EffectKind, RecordedEffect};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    ActivityMark, AeonLaunchSpec, AgentLaunchSpec, BranchUpdate, Checkout, ClassifierOverrideStat, CommitMessage,
    Cooldown, DaemonPollingState, DigestSnapshot, HarnessLauncher, HeldMessage, IssueId, LaunchOutcome, LedgerStore,
    MirrorStore, NamedTab, NewStoredSpec, OverrideRecord, ProjectMirrorState, RepoId, Resolution, RunRecord,
    SleepInhibitor, SnagInput, SnagRecord, SpecReviewOutcome, SpecStore, StackedBase, StatusVerdict, StoredSpec,
    SwarmRuntimeState, TerminalInfo, TriageVerdictRecord, WorktreeManager,
};

use super::{ControllerOptions, DaemonDeps};
use crate::digest::DigestDelivery;

/// Locks `value`, failing the test if another thread panicked while holding it.
pub(crate) fn locked<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().expect("fake's lock")
}

/// Every port a pass needs.
#[derive(Default)]
pub(crate) struct Fakes {
    pub(crate) ledger: LoopLedger,
    pub(crate) swarm: FakeSwarm,
    pub(crate) launcher: CountingLauncher,
    pub(crate) log: CaptureLog,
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
            log: &self.log,
            decision_model: &|_| Ok(None),
        }
    }
}

/// Returns the options of a loop that waits five minutes between passes and checks every 30 seconds.
pub(crate) fn options<N>(now_epoch_secs: N) -> ControllerOptions<N, fn() -> Option<DigestDelivery>, io::Sink> {
    ControllerOptions {
        interval: Duration::from_secs(300),
        poll_step: Duration::from_secs(30),
        now_epoch_secs,
        connect_digest: || None,
        stderr: io::sink(),
    }
}

/// Ledger that keeps the polling state and the recorded effects.
#[derive(Default)]
pub(crate) struct LoopLedger {
    pub(crate) state: Cell<DaemonPollingState>,
    effects: RefCell<Vec<EffectKey>>,
}

impl LedgerStore for LoopLedger {
    fn daemon_polling_state(&self) -> Result<DaemonPollingState> {
        Ok(self.state.get())
    }
    fn set_daemon_polling_state(&self, state: DaemonPollingState, _: u64) -> Result<()> {
        self.state.set(state);
        Ok(())
    }
    fn record_triage_verdict(&self, _: &TriageVerdictRecord) -> Result<()> {
        Ok(())
    }
    fn record_override(&self, _: &OverrideRecord) -> Result<()> {
        Ok(())
    }
    fn held_classifiers_for_sha(&self, _: &RepoId, _: u64, _: &str) -> Result<Option<Vec<String>>> {
        Ok(None)
    }
    fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
        Ok(Vec::new())
    }
    fn record_run_start(&self, _: &RunRecord) -> Result<()> {
        Ok(())
    }
    fn record_fingerprint(&self, _: &RepoId, _: &IssueId, fp: &Fingerprint) -> Result<Fingerprint> {
        Ok(fp.clone())
    }
    fn fingerprints(&self, _: &RepoId, _: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>> {
        Ok(Vec::new())
    }
    fn ci_repair_attempts(&self, _: &RepoId, _: u64, _: &str) -> Result<u32> {
        Ok(0)
    }
    fn record_ci_repair_attempt(&self, _: &RepoId, _: u64, _: &str, _: &str, _: u64) -> Result<u32> {
        Ok(1)
    }
    fn handed_over_verdict(&self, _: &RepoId, _: u64, _: &str) -> Result<Option<StatusVerdict>> {
        Ok(None)
    }
    fn record_handed_over_verdict(&self, _: &RepoId, _: u64, _: &str, _: &StatusVerdict) -> Result<()> {
        Ok(())
    }
    fn record_resolution(&self, _: &Resolution) -> Result<()> {
        Ok(())
    }
    fn resolution_on_branch(&self, _: &RepoId, _: &str, _: TrackerKind) -> Result<Option<Resolution>> {
        Ok(None)
    }
    fn is_effect_applied(&self, key: &EffectKey) -> Result<bool> {
        Ok(self.effects.borrow().contains(key))
    }
    fn record_effect(&self, key: &EffectKey, _: u64) -> Result<()> {
        self.effects.borrow_mut().push(key.clone());
        Ok(())
    }
    fn applied_effects(&self, _: EffectKind, _: &str) -> Result<Vec<AppliedEffect>> {
        Ok(Vec::new())
    }
    fn count_effects(&self, _: EffectKind, _: &str) -> Result<u64> {
        Ok(0)
    }
    fn record_branch_update(&self, _: &RepoId, _: &BranchUpdate) -> Result<()> {
        Ok(())
    }
    fn latest_branch_updates(&self, _: &RepoId) -> Result<Vec<BranchUpdate>> {
        Ok(Vec::new())
    }
    fn record_stacked_base(&self, _: &RepoId, _: u64, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
    fn stacked_bases(&self, _: &RepoId) -> Result<Vec<StackedBase>> {
        Ok(Vec::new())
    }
    fn upsert_snag(&self, _: &str, _: &SnagInput) -> Result<SnagRecord> {
        Err(Error::Config("unused in test".to_owned()))
    }
    fn link_snag_issue(&self, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
    fn list_recent_snags(&self, _: usize) -> Result<Vec<SnagRecord>> {
        Ok(Vec::new())
    }
    fn last_digest_cursor(&self) -> Result<Option<String>> {
        Ok(None)
    }
    fn record_digest_sent(&self, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
    fn digest_snapshot(&self, _: Option<&str>) -> Result<DigestSnapshot> {
        Ok(DigestSnapshot::default())
    }
    fn effects_of_kind(&self, _: EffectKind) -> Result<Vec<RecordedEffect>> {
        Ok(Vec::new())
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
    fn set_aeon_limit(&self, terminal: &str, until: u64) -> Result<()> {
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
    fn shared_target_dir(&self, repo_path: &Path) -> PathBuf {
        repo_path.to_path_buf()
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
        self.lines.borrow_mut().push(event.describe(&|s| s.to_string()));
        Ok(())
    }
    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }
    fn path(&self) -> Option<&Path> {
        None
    }
}

#[derive(Default)]
pub(crate) struct NoopInhibitor;
impl SleepInhibitor for NoopInhibitor {
    fn acquire(&mut self, _: &str) -> Result<()> {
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
    fn post_spec_draft(&self, _: &StoredSpec, _: &str) -> Result<()> {
        Ok(())
    }
    fn record_spec_verdict(&self, _: &RepoId, _: &IssueId, _: u64, _: SpecReviewOutcome, _: u64) -> Result<()> {
        Ok(())
    }
    fn spec_reviewed(&self, _: &RepoId, _: &IssueId, _: u64) -> Result<bool> {
        Ok(false)
    }
}
