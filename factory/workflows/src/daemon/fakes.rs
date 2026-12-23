//! Port fakes the daemon's unit tests share.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::effect::{AppliedEffect, EffectKey, EffectKind, RecordedEffect};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    ActivityMark, AeonLaunchSpec, AgentLaunchSpec, BranchUpdate, Checkout, ClassifierOverrideStat, CommitMessage,
    DaemonPollingState, DigestSnapshot, HarnessLauncher, HeldMessage, IssueId, LaunchOutcome, LedgerStore, MirrorStore,
    NamedTab, NewStoredSpec, OverrideRecord, ProjectMirrorState, RepoId, Resolution, RunRecord, SnagInput, SnagRecord,
    SpecReviewOutcome, SpecStore, StackedBase, StatusVerdict, StoredSpec, SwarmRuntimeState, TerminalInfo,
    TriageVerdictRecord, WorktreeManager,
};

#[derive(Default)]
pub(super) struct LoopLedger {
    state: Cell<Option<DaemonPollingState>>,
    effects: Vec<(EffectKind, RecordedEffect)>,
}

impl LoopLedger {
    pub(super) fn new(initial: DaemonPollingState) -> Self {
        Self { state: Cell::new(Some(initial)), effects: Vec::new() }
    }

    pub(super) fn with_effects(effects: Vec<(EffectKind, RecordedEffect)>) -> Self {
        Self { state: Cell::default(), effects }
    }
}

impl LedgerStore for LoopLedger {
    fn daemon_polling_state(&self) -> Result<DaemonPollingState> {
        Ok(self.state.get().unwrap_or(DaemonPollingState::Polling))
    }
    fn set_daemon_polling_state(&self, state: DaemonPollingState, _: u64) -> Result<()> {
        self.state.set(Some(state));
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
    fn is_effect_applied(&self, _: &EffectKey) -> Result<bool> {
        Ok(false)
    }
    fn record_effect(&self, _: &EffectKey, _: u64) -> Result<()> {
        Ok(())
    }
    fn applied_effects(&self, kind: EffectKind, subject: &str) -> Result<Vec<AppliedEffect>> {
        let matching = self.effects.iter().filter(|(held, effect)| *held == kind && effect.subject == subject);
        Ok(matching
            .map(|(_, effect)| AppliedEffect { event: effect.event.clone(), applied_at: effect.applied_at })
            .collect())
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

pub(super) struct NoopRuntime;
impl SwarmRuntimeState for NoopRuntime {
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        Ok(Vec::new())
    }
    fn save_agent_activity(&self, _: &[ActivityMark]) -> Result<()> {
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
    fn set_harness_cooldown(&self, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
    fn is_model_in_cooldown(&self, _: &str, _: &str, _: u64) -> Result<bool> {
        Ok(false)
    }
    fn set_model_cooldown(&self, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
}

impl MirrorStore for NoopRuntime {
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

pub(super) struct NoopWorktrees;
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
pub(super) struct CountingLauncher {
    pub(super) list_calls: AtomicUsize,
}
impl HarnessLauncher for CountingLauncher {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        self.list_calls.fetch_add(1, Ordering::Relaxed);
        Ok(Vec::new())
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
pub(super) struct CaptureLog {
    pub(super) lines: RefCell<Vec<String>>,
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

pub(super) struct TestSpecStore;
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
