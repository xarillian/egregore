use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::adversarial_review::{ChangeReview, ReviewId};
use crate::aeon::{AEON_HARNESS_LABEL, AEON_ROLE_LABEL, AEON_ROLE_VALUE, is_aeon_terminal};
use crate::daemon::DaemonConfig;
use crate::daemon::comment_handover::comment_key;
use crate::daemon::effect::{EffectKey, EffectKind};
use crate::daemon::implementing_agent::{ImplementingAgent, classify_agents, innermost_checkout};
use crate::daemon::stall::{EndedCooldown, RecordedPause, StallFollowUp, follow_up};
use crate::daemon::work_state::{Condition, KeptUntil};
use crate::daemon_log::ClosedTerminal;
use crate::fingerprint::Fingerprint;
use crate::ports::{
    ActivityMark, AeonLaunchSpec, AgentLaunchSpec, AgentStage, ArchonWorktree, BranchUpdate, Checkout, ChosenIssues,
    IssueId, LaunchRoom, Letter, Mention, OpenIssueQuestion, OpenPullRequest, OpenRequest, PullRequestChanges,
    PullRequestOrigin, RepoId, ReviewAnswer, SpecOnBoard, SpecReview, SpecRuling, SpecVerdict, StallAnswer,
    StallOutcome, StalledRun, StatusVerdict, StopRequest, TerminalActivity, TerminalInfo,
};

use super::*;
use egregore_contracts::board_name;

/// Latest spec submitted in an issue's current claim episode, and where its review stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmittedSpec {
    pub episode: u64,
    pub revision: u32,
    pub review: SpecReview,
    /// Keys of the review requests and denials agents already received about the issue's specs.
    pub delivered: BTreeSet<EffectKey>,
}

impl SubmittedSpec {
    /// Returns the ruling that denied this revision, or `None` when it has another ruling or none.
    #[must_use]
    pub fn denied_ruling(&self) -> Option<&SpecRuling> {
        match &self.review {
            SpecReview::Ruled(ruling) if ruling.verdict == SpecVerdict::Denied => Some(ruling),
            SpecReview::Ruled(_) | SpecReview::WithAeon | SpecReview::WithOperator => None,
        }
    }

    /// Returns whether this revision was denied and a spec agent has the reason.
    #[must_use]
    pub fn is_returned(&self) -> bool {
        let revision = format!("episode {} revision {} ", self.episode, self.revision);
        self.delivered.iter().any(|key| key.kind == EffectKind::SpecReturn && key.event.starts_with(&revision))
    }
}

/// When the daemon failed to judge a pull request's head (Unix epoch seconds), and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedJudgement {
    pub failed_at: u64,
    /// `None` when a build that kept no reason recorded the failure.
    pub reason: Option<String>,
}

/// Preloaded ledger state read once during observation so reconcilers stay pure and synchronous.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerSnapshot {
    /// When each cooling harness's cooldown ends (Unix epoch seconds).
    pub cooling_harnesses: BTreeMap<String, u64>,
    /// When the cooldown of each `(harness, model)` of a cooling role pool entry ends (Unix epoch seconds).
    pub cooling_models: BTreeMap<(String, String), u64>,
    /// Since when agents are at their shared memory limit (Unix epoch seconds), or `None` while they are below it.
    pub memory_limit_since: Option<u64>,
    pub ci_repair_attempts: BTreeMap<(RepoId, u64, String), u32>,
    /// Issues that wait for the operator to say whether to start them.
    pub issue_questions: Vec<OpenIssueQuestion>,
    /// Specs the operator has not ruled on.
    pub specs_on_board: Vec<SpecOnBoard>,
    /// How often the daemon claimed each listed issue that it could pick up, that is in progress, or that has a spec on the
    /// board.
    pub claim_episodes: BTreeMap<(RepoId, IssueId), u64>,
    /// Issues among `claim_episodes` that the daemon launched an agent for and did not claim yet.
    pub unclaimed_launches: BTreeSet<(RepoId, IssueId)>,
    /// Specs submitted for claimed issues in their current claim episode, until an implementing agent takes over.
    pub awaiting_handover: BTreeMap<(RepoId, IssueId), SubmittedSpec>,
    /// Branches of managed worktrees whose issue an agent closed as already solved in the issue's current claim
    /// episode, leaving out branches with commits beyond the default branch.
    pub resolved_branches: BTreeSet<(RepoId, String)>,
    /// Keys of snapshot comments already handed to an agent or skipped.
    pub handled_comments: BTreeSet<EffectKey>,
    /// The heads of each pull request that an agent took back after review triage sent them back, by pull request whose
    /// current head it sent back.
    pub sent_back_heads: BTreeMap<(RepoId, u64), BTreeSet<String>>,
    /// Conflict hand-overs per conflicting open pull request's head, counted apart from `ci_repair_attempts`.
    pub conflict_repair_attempts: BTreeMap<(RepoId, u64, String), u64>,
    /// The daemon's last failure to judge an open pull request's head.
    pub failed_judgements: BTreeMap<(RepoId, u64, String), FailedJudgement>,
    /// Latest branch update of each open pull request whose agent has yet to hear of it.
    pub pending_branch_updates: BTreeMap<RepoId, Vec<BranchUpdate>>,
    /// Closes of each open pull request that returned its issue to implementation, by repository and number.
    pub returns: BTreeMap<(RepoId, u64), u64>,
    /// Claimed issues in spec-enabled projects whose current claim episode has no submitted spec, by that episode.
    pub unspecced: BTreeMap<(RepoId, IssueId), u64>,
    /// Activity marks of live agent terminals, advanced to this pass, by terminal address.
    pub activity: BTreeMap<String, ActivityMark>,
    /// Runs the daemon stopped for a stall and whose work has no agent yet, oldest first.
    pub stalled_runs: Vec<StalledRun>,
    /// Where the question about each of `stalled_runs` stands, by board thread.
    pub stall_answers: BTreeMap<String, StallAnswer>,
    /// Every review of the changes that have one whose end the implementing agent has not heard or whose reviewer is not
    /// closed, oldest first in each change.
    pub change_reviews: Vec<ChangeReview>,
    /// Where the open question about each of `change_reviews` stands, by board thread.
    pub review_answers: BTreeMap<String, ReviewAnswer>,
    /// When the stall watch nudged an agent, by stall subject and event.
    pub nudges: BTreeMap<(String, String), u64>,
    /// Usage-limit pauses recorded with a reset time, by stall subject.
    pub usage_limit_pauses: BTreeMap<String, Vec<RecordedPause>>,
    /// Cooldowns that the operator ended early, by harness.
    pub ended_cooldowns: BTreeMap<String, Vec<EndedCooldown>>,

    /// Approvals and questions no one has answered, oldest first.
    pub open_requests: Vec<OpenRequest>,
    /// Open stop requests of live terminals.
    pub stop_requests: Vec<StopRequest>,
    /// News from the board each live agent has not heard, by its board name.
    pub letters: BTreeMap<String, Vec<Letter>>,
    /// The operator's mentions, each with the names no agent has heard it under.
    pub mentions: Vec<Mention>,
    /// Keys of the notices already posted about `mentions`.
    pub mention_notices: BTreeSet<EffectKey>,
    /// Fingerprint stored for each issue the daemon launched an agent for.
    pub fingerprints: BTreeMap<(RepoId, IssueId), Fingerprint>,
    /// Fingerprint stored for each pull request that a repair took and no issue's fingerprint covers.
    pub pull_request_fingerprints: BTreeMap<(RepoId, u64), Fingerprint>,
    /// The worktrees of every archon, each of which owns its branch.
    pub archon_worktrees: Vec<ArchonWorktree>,
    /// Pull requests with mail that their archon has not finished.
    pub mailed_pull_requests: BTreeSet<(RepoId, u64)>,
    /// `Review triage` verdict last handed to the agent on each open pull request's head.
    pub handed_over_verdicts: BTreeMap<(RepoId, u64, String), StatusVerdict>,
    /// Open pull request heads a re-approval notice named, which came from updating an approved branch.
    pub reapproval_heads: BTreeSet<(RepoId, u64, String)>,
    /// What the operator chose about single issues, with the last change of each.
    pub issue_choices: ChosenIssues,
    /// The operator's last change of each held pull request.
    pub pull_request_changes: PullRequestChanges,
    /// The IDs of the operator's send-backs that an agent took.
    pub taken_send_backs: BTreeSet<u64>,
    /// The pull requests that the operator sent back and that are with an agent, in a ledger without `issue_choices`,
    /// whose holds and pauses decide it. `None` in a ledger that has them.
    pub standing_send_backs: Option<BTreeSet<(RepoId, u64)>>,
}

impl LedgerSnapshot {
    /// Returns the oldest approval or question `agent` asked for and has no answer to.
    #[must_use]
    pub fn open_request_of(&self, agent: &str) -> Option<&OpenRequest> {
        self.open_requests.iter().find(|request| request.agent == agent)
    }

    /// Adds `letter` to the news waiting for the agent named `to`. A letter that already waits there gains the addressees
    /// instead, so the agent reads it once.
    pub fn address(&mut self, to: String, letter: Letter) {
        let waiting = self.letters.entry(to).or_default();
        match waiting.iter_mut().find(|earlier| earlier.id == letter.id) {
            Some(earlier) => earlier.addressees.extend(letter.addressees),
            None => waiting.push(letter),
        }
    }
}

/// Mutable in-pass delta applied by the executor so later reconcilers see earlier effects without mutating
/// [`WorldSnapshot`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassOverlay {
    pub removed_worktrees: BTreeSet<(RepoId, PathBuf)>,
    pub killed_terminals: BTreeSet<String>,
    pub launched_agents: Vec<TerminalInfo>,
    pub launched_branches: BTreeSet<(RepoId, String)>,
    pub messaged_terminals: BTreeSet<String>,
    pub claimed_issues: BTreeSet<(RepoId, IssueId)>,
    pub reverted_issues: BTreeSet<(RepoId, IssueId)>,
    /// Offered issues that passed issue triage in this pass and wait for dispatch to claim them.
    pub passed_triage: BTreeSet<(RepoId, IssueId)>,
    /// Offered issues that issue triage sent back to the maintainer in this pass, so they left the queue.
    pub sent_back: BTreeSet<(RepoId, IssueId)>,
    /// Listed issues that issue triage found outside the triage stage in this pass, so it did not judge them.
    pub left_triage_stage: BTreeSet<(RepoId, IssueId)>,
    /// Board threads on which this pass asked the operator whether to start an offered issue.
    pub asked_issues: BTreeMap<(RepoId, IssueId), String>,
    /// Board threads of the issue questions this pass withdrew.
    pub withdrawn_questions: BTreeSet<String>,
    /// When each cooldown this pass set ends (Unix epoch seconds), by harness.
    pub cooling_harnesses: BTreeMap<String, u64>,
    /// Since when agents are at their shared memory limit (Unix epoch seconds), once this pass has seen them there.
    pub memory_limit_since: Option<u64>,
    pub taken_terminal_names: BTreeSet<String>,
    pub handled_comments: BTreeSet<EffectKey>,
    /// Fingerprints minted for issues whose first agent launched in this pass.
    pub minted: BTreeMap<(RepoId, IssueId), Fingerprint>,
    /// Pull requests whose archon got mail in this pass.
    pub mailed_pull_requests: BTreeSet<(RepoId, u64)>,
    /// Terminals of the agents this pass stopped for a stall.
    pub stalled_terminals: BTreeSet<String>,
    /// How each stall that this pass ended, or whose issue it sent back, did, by run.
    pub ended_stalls: BTreeMap<u64, StallOutcome>,
    /// Board threads on which this pass asked the operator about a stall, by run.
    pub asked_stalls: BTreeMap<u64, String>,
    /// Harnesses that could not resume a session in this pass.
    pub harnesses_not_resuming: BTreeSet<String>,
    /// Harnesses on which a new agent did not start in time in this pass.
    pub harnesses_not_starting: BTreeSet<String>,
    /// Runs whose session this pass gave up.
    pub lost_sessions: BTreeSet<u64>,
    /// Reviews that this pass started, moved on, or ended, so that the ledger it read no longer says where they stand.
    pub advanced_reviews: BTreeSet<ReviewId>,
    /// Board threads on which this pass asked the operator about a review.
    pub asked_reviews: BTreeMap<ReviewId, String>,
}

/// What holds the work of an agent that the daemon stopped for a stall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StallHold<'a> {
    /// The stall waits for its follow-up.
    Open(&'a StalledRun),
    /// The agent was stopped, or its work sent back, in this pass. The next pass decides what follows.
    Settling(AgentStage),
}

impl StallHold<'_> {
    /// Returns what the work waits for: the operator, or the agent that goes on with it.
    pub(crate) fn condition(self, world: &WorldView<'_>) -> Condition {
        let (stage, with_operator) = match self {
            Self::Open(stalled) => (stalled.run.stage, world.stall_with_operator(stalled)),
            Self::Settling(stage) => (stage, None),
        };
        with_operator.unwrap_or_else(|| Condition::working_at(stage))
    }
}

impl PassOverlay {
    /// Returns the `observed` terminals and the agents this pass launched, less the terminals it closed.
    pub fn live_terminals<'a>(&'a self, observed: &'a [TerminalInfo]) -> impl Iterator<Item = &'a TerminalInfo> {
        observed.iter().chain(&self.launched_agents).filter(|t| !self.killed_terminals.contains(&t.address))
    }

    /// Marks a worktree and its occupied terminals as removed in this pass.
    pub fn remove_worktree(&mut self, repo: &RepoId, path: &Path, killed: &[ClosedTerminal]) {
        self.removed_worktrees.insert((repo.clone(), path.to_path_buf()));
        for terminal in killed {
            self.killed_terminals.insert(terminal.address.clone());
        }
    }

    /// Marks terminals closed in this pass so later reconcilers no longer see them.
    pub fn close_terminals(&mut self, addresses: &[String]) {
        self.killed_terminals.extend(addresses.iter().cloned());
    }

    /// Reserves a terminal display name before launching so failover retries never collide on a failed handle.
    pub fn reserve_terminal_name(&mut self, name: String) {
        self.taken_terminal_names.insert(name);
    }

    /// Records an agent launched in this pass so later reconcilers count its slot and occupied branch.
    pub fn add_agent(&mut self, spec: &AgentLaunchSpec, address: String) {
        let mut labels = BTreeMap::from([
            (HARNESS_LABEL.to_owned(), spec.harness.clone()),
            (REPO_LABEL.to_owned(), spec.repo.to_string()),
            (MODEL_LABEL.to_owned(), spec.model.clone()),
        ]);
        labels.extend(spec.work_labels());
        self.taken_terminal_names.insert(spec.name.clone());
        self.launched_agents.push(TerminalInfo {
            address,
            name: Some(spec.name.clone()),
            cwd: spec.worktree.clone(),
            status_state: "working".to_owned(),
            labels,
            activity: TerminalActivity::default(),
        });
        // A reviewer works in a copy, so the branch stays free for its implementing agent.
        if spec.room == LaunchRoom::Servitor {
            self.launched_branches.insert((spec.repo.clone(), spec.branch.clone()));
        }
    }

    /// Records an aeon terminal launched in this pass. Leaves `egregore.harness` off so it holds no slot.
    pub fn add_aeon(&mut self, spec: &AeonLaunchSpec, address: String) {
        let mut labels = BTreeMap::from([
            (AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned()),
            (AEON_HARNESS_LABEL.to_owned(), spec.harness.clone()),
        ]);
        if !spec.model.trim().is_empty() {
            labels.insert(MODEL_LABEL.to_owned(), spec.model.clone());
        }
        self.taken_terminal_names.insert(spec.name.clone());
        self.launched_agents.push(TerminalInfo {
            address,
            name: Some(spec.name.clone()),
            cwd: spec.cwd.clone(),
            status_state: "working".to_owned(),
            labels,
            activity: TerminalActivity::default(),
        });
    }

    /// Records the fingerprint stored for `issue_id` in `repo` when its agent launched in this pass.
    pub fn mint(&mut self, repo: &RepoId, issue_id: &IssueId, fingerprint: Fingerprint) {
        self.minted.insert((repo.clone(), issue_id.clone()), fingerprint);
    }

    /// Records that this pass claimed `issue_id` on `repo`.
    pub fn claim_issue(&mut self, repo: &RepoId, issue_id: &IssueId) {
        self.claimed_issues.insert((repo.clone(), issue_id.clone()));
    }

    /// Records that `issue_id` in `repo` passed issue triage in this pass.
    pub fn pass_triage(&mut self, repo: &RepoId, issue_id: &IssueId) {
        self.passed_triage.insert((repo.clone(), issue_id.clone()));
    }

    /// Records that issue triage sent `issue_id` in `repo` back to the maintainer in this pass.
    pub fn send_back(&mut self, repo: &RepoId, issue_id: &IssueId) {
        self.sent_back.insert((repo.clone(), issue_id.clone()));
    }

    /// Records that issue triage found `issue_id` in `repo` outside the triage stage in this pass.
    pub fn leave_triage_stage(&mut self, repo: &RepoId, issue_id: &IssueId) {
        self.left_triage_stage.insert((repo.clone(), issue_id.clone()));
    }

    /// Counts the issues issue triage read in this pass: those it judged, whichever way the verdict went, and those it
    /// found outside the triage stage.
    #[must_use]
    pub fn triaged_issues(&self) -> usize {
        self.passed_triage.len() + self.sent_back.len() + self.asked_issues.len() + self.left_triage_stage.len()
    }

    /// Records that this pass asked the operator on `thread` whether to start `issue_id` in `repo`.
    pub fn ask_about_issue(&mut self, repo: &RepoId, issue_id: &IssueId, thread: String) {
        self.asked_issues.insert((repo.clone(), issue_id.clone()), thread);
    }

    /// Records that this pass withdrew the issue question in `thread`.
    pub fn withdraw_question(&mut self, thread: &str) {
        self.withdrawn_questions.insert(thread.to_owned());
    }

    /// Records that this pass reverted an unauthorized move to `Ready` on `issue_id` in `repo`.
    pub fn revert_issue(&mut self, repo: &RepoId, issue_id: &IssueId) {
        self.reverted_issues.insert((repo.clone(), issue_id.clone()));
    }

    /// Records that `harness` hit a rate limit and cools down until `until` (Unix epoch seconds).
    pub fn cool_down(&mut self, harness: &str, until: u64) {
        let end = self.cooling_harnesses.entry(harness.to_owned()).or_default();
        *end = until.max(*end);
    }

    /// Records since when agents are at their shared memory limit. `None` keeps what the pass saw before, so the hold
    /// lasts until the pass ends.
    pub fn hold_at_memory_limit(&mut self, since: Option<u64>) {
        self.memory_limit_since = self.memory_limit_since.or(since);
    }

    /// Records that a terminal was sent a prompt in this pass so later reconcilers treat it as busy.
    pub fn message_terminal(&mut self, address: impl Into<String>) {
        self.messaged_terminals.insert(address.into());
    }

    /// Records that the archon of pull request `pr_number` in `repo` got mail in this pass, so later reconcilers treat it
    /// as busy.
    pub fn mail_pull_request(&mut self, repo: &RepoId, pr_number: u64) {
        self.mailed_pull_requests.insert((repo.clone(), pr_number));
    }

    /// Records that this pass stopped the stalled agent in the terminal at `address`.
    pub fn stop_stalled(&mut self, address: &str) {
        self.killed_terminals.insert(address.to_owned());
        self.stalled_terminals.insert(address.to_owned());
    }

    /// Records how the stall of `run` ended in this pass, or that its issue was sent back.
    pub fn end_stall(&mut self, run: u64, outcome: StallOutcome) {
        self.ended_stalls.insert(run, outcome);
    }

    /// Records that this pass asked the operator in `thread` about the stall of `run`.
    pub fn ask_about_stall(&mut self, run: u64, thread: String) {
        self.asked_stalls.insert(run, thread);
    }

    /// Records that `harness` could not resume a session in this pass.
    pub fn fail_resume(&mut self, harness: &str) {
        self.harnesses_not_resuming.insert(harness.to_owned());
    }

    /// Records that a new agent on `harness` did not start in time in this pass.
    pub fn fail_start(&mut self, harness: &str) {
        self.harnesses_not_starting.insert(harness.to_owned());
    }

    /// Records that this pass gave up the session of `run`.
    pub fn lose_session(&mut self, run: u64) {
        self.lost_sessions.insert(run);
    }

    /// Records that this pass started, moved on, or ended review `id`.
    pub fn advance_review(&mut self, id: &ReviewId) {
        self.advanced_reviews.insert(id.clone());
    }

    /// Records that this pass asked the operator in `thread` about review `id`.
    pub fn ask_about_review(&mut self, id: &ReviewId, thread: String) {
        self.asked_reviews.insert(id.clone(), thread);
    }

    /// Records comments handed to an agent or skipped in this pass, by key.
    pub fn handle_comments(&mut self, keys: impl IntoIterator<Item = EffectKey>) {
        self.handled_comments.extend(keys);
    }
}

/// Combined read-only view over the pass config, snapshot, diff, ledger snapshot, and in-pass overlay.
#[derive(Debug)]
pub struct WorldView<'a> {
    pub config: &'a DaemonConfig,
    pub snapshot: &'a WorldSnapshot,
    pub diff: &'a WorldDiff,
    pub ledger: &'a LedgerSnapshot,
    pub overlay: &'a PassOverlay,
}

impl<'a> WorldView<'a> {
    /// Iterates over all live terminals, including agents launched earlier in this pass and excluding killed ones.
    pub fn active_terminals(&self) -> impl Iterator<Item = &'a TerminalInfo> {
        self.overlay.live_terminals(&self.snapshot.terminals)
    }

    /// Returns active terminals whose working directory equals or lies inside `root`.
    pub fn terminals_in(&self, root: &'a Path) -> impl Iterator<Item = &'a TerminalInfo> {
        self.active_terminals().filter(move |t| t.cwd == root || t.cwd.starts_with(root))
    }

    /// Returns the live agents at `stage` labelled with `issue_id` in `repo`.
    pub fn agents_on(
        &self,
        repo: &RepoId,
        issue_id: &IssueId,
        stage: AgentStage,
    ) -> impl Iterator<Item = &'a TerminalInfo> {
        let stage = stage.as_str();
        let at_stage = move |t: &&TerminalInfo| t.labels.get(STAGE_LABEL).map(String::as_str) == Some(stage);
        self.agents_labelled(repo, issue_id).filter(at_stage)
    }

    /// Returns the live agents labelled with `issue_id` in `repo`, at any stage.
    pub(crate) fn agents_labelled(&self, repo: &RepoId, issue_id: &IssueId) -> impl Iterator<Item = &'a TerminalInfo> {
        let (repo, issue) = (repo.to_string(), issue_id.to_string());
        self.active_terminals().filter(move |t| {
            let label = |key: &str| t.labels.get(key).map(String::as_str);
            label(REPO_LABEL) == Some(repo.as_str()) && label(ISSUE_LABEL) == Some(issue.as_str())
        })
    }

    /// Returns whether the agent at `address` was launched earlier in this pass.
    #[must_use]
    pub(crate) fn was_launched_this_pass(&self, address: &str) -> bool {
        self.overlay.launched_agents.iter().any(|agent| agent.address == address)
    }

    /// Returns whether `terminal` is taken: its agent is mid-turn, was messaged earlier in this pass, was asked to
    /// stop and has not been told to continue, or works on an issue that the operator paused. No reconciler messages or closes a busy agent for new work, or launches
    /// another on its branch.
    #[must_use]
    pub fn is_terminal_busy(&self, terminal: &TerminalInfo) -> bool {
        self.is_terminal_mid_turn(terminal) || self.has_stop_request(terminal) || self.is_paused_agent(terminal)
    }

    /// Returns whether the agent in `terminal` is working or was messaged earlier in this pass.
    #[must_use]
    pub(crate) fn is_terminal_mid_turn(&self, terminal: &TerminalInfo) -> bool {
        is_busy_status(&terminal.status_state) || self.overlay.messaged_terminals.contains(&terminal.address)
    }

    /// Returns whether the agent in `terminal` was asked to stop, has ended its turn, and has yet to be told to
    /// continue.
    #[must_use]
    pub(crate) fn rests_after_stop_request(&self, terminal: &TerminalInfo) -> bool {
        self.has_stop_request(terminal) && !self.is_terminal_mid_turn(terminal)
    }

    /// Returns whether the agent in `terminal` had an open stop request when the pass began.
    #[must_use]
    pub fn has_stop_request(&self, terminal: &TerminalInfo) -> bool {
        self.ledger.stop_requests.iter().any(|request| request.is_open() && request.is_for(terminal))
    }

    /// Returns whether `terminal` holds a slot on its harness: a daemon agent holds one while it works or once the
    /// daemon messaged it this pass, and gives it up when it goes idle, done, or into error, though its terminal and
    /// claim stay.
    #[must_use]
    pub fn holds_slot(&self, terminal: &TerminalInfo) -> bool {
        terminal.labels.contains_key(HARNESS_LABEL) && self.is_terminal_mid_turn(terminal)
    }

    /// Counts the agents holding a slot per repository.
    #[must_use]
    pub fn active_runs_by_repo(&self) -> BTreeMap<RepoId, usize> {
        let mut counts = BTreeMap::new();
        for term in self.active_terminals() {
            if self.holds_slot(term)
                && let Some(repo_str) = term.labels.get(REPO_LABEL)
                && let Ok(repo) = RepoId::parse(repo_str)
            {
                *counts.entry(repo).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Returns `repo`'s project as this pass observed it.
    #[must_use]
    pub fn project(&self, repo: &RepoId) -> Option<&'a ProjectWorld> {
        self.snapshot.project(repo)
    }

    /// Returns the open pull request `number` of `repo`, with its project.
    pub(crate) fn open_pull_request(
        &self,
        repo: &RepoId,
        number: u64,
    ) -> Option<(&'a ProjectWorld, &'a OpenPullRequest)> {
        let project = self.project(repo)?;
        Some((project, project.open_pull_request(number)?))
    }

    /// Returns all live branch checkouts in `repo`, excluding worktrees removed earlier in this pass.
    ///
    /// Returns `None` when `repo` is unknown or its checkouts were not freshly read.
    #[must_use]
    pub fn active_checkouts(&self, repo: &RepoId) -> Option<Vec<&'a Checkout>> {
        let checkouts = self.project(repo)?.checkouts.as_ref()?;
        Some(checkouts.iter().filter(|c| !self.is_worktree_removed(repo, &c.path)).collect())
    }

    /// Returns the fingerprint stored for `issue_id` in `repo`, or minted for it earlier in this pass.
    #[must_use]
    pub fn issue_fingerprint(&self, repo: &RepoId, issue_id: &IssueId) -> Option<&'a Fingerprint> {
        let key = (repo.clone(), issue_id.clone());
        self.ledger.fingerprints.get(&key).or_else(|| self.overlay.minted.get(&key))
    }

    /// Returns whether egregore dispatched `issue` of `project`: the ledger holds its fingerprint or its claim, a live
    /// agent is labelled with it, or its branch has a managed worktree. The claimed stage alone does not show that, since
    /// a person can move an issue there.
    #[must_use]
    pub fn is_dispatched(&self, project: &ProjectWorld, issue: &QueuedIssue) -> bool {
        let (repo, id) = (&project.repo, &issue.issue_id);
        self.is_issue_claimed(repo, id)
            || self.issue_fingerprint(repo, id).is_some()
            || self.agents_labelled(repo, id).next().is_some()
            || project.worktrees.as_slice().iter().any(|state| state.worktree.branch == issue.branch())
    }

    /// Returns the issue in `repo` that `fingerprint` is stored or was minted for, with the stored fingerprint.
    pub(crate) fn fingerprint_owner(
        &self,
        repo: &RepoId,
        fingerprint: &Fingerprint,
    ) -> Option<(&'a IssueId, &'a Fingerprint)> {
        let mut known = self.ledger.fingerprints.iter().chain(&self.overlay.minted);
        let ((_, issue), stored) = known.find(|((owner, _), stored)| owner == repo && *stored == fingerprint)?;
        Some((issue, stored))
    }

    /// Returns the fingerprint stored for pull request `number` in `repo` itself.
    pub(crate) fn own_fingerprint(&self, repo: &RepoId, number: u64) -> Option<&'a Fingerprint> {
        self.ledger.pull_request_fingerprints.get(&(repo.clone(), number))
    }

    /// Returns the number of the pull request in `repo` that `fingerprint` is stored for itself.
    pub(crate) fn pull_request_of_fingerprint(&self, repo: &RepoId, fingerprint: &Fingerprint) -> Option<u64> {
        let mut stored = self.ledger.pull_request_fingerprints.iter();
        stored.find(|((of, _), own)| of == repo && *own == fingerprint).map(|((_, number), _)| *number)
    }

    /// Returns whether an open pull request in `repo` other than `pr` carries `fingerprint` in its body. Unread pull
    /// requests may. One from a fork never counts, or anyone could copy a marker and stop the work on `pr`.
    pub(crate) fn is_marked_elsewhere(&self, repo: &RepoId, pr: &OpenPullRequest, fingerprint: &Fingerprint) -> bool {
        let open_prs = self.project(repo).and_then(|project| project.open_prs.as_ref());
        open_prs.is_none_or(|open_prs| {
            open_prs.iter().any(|other| {
                other.number != pr.number
                    && other.origin == PullRequestOrigin::SameRepository
                    && Fingerprint::in_body(&other.body).as_ref() == Some(fingerprint)
            })
        })
    }

    /// Returns the worktree of the archon that owns `pr`'s branch. A pull request from a fork has none, since its branch
    /// only shares the name.
    pub(crate) fn archon_worktree_of(&self, repo: &RepoId, pr: &OpenPullRequest) -> Option<&'a ArchonWorktree> {
        self.ledger.archon_worktrees.iter().find(|owned| is_head_of(owned, repo, pr))
    }

    /// Returns the fingerprint of the archon's worktree on `pr`'s branch, else the one stored for `pr` itself, else the
    /// one its body carries when it names an issue the daemon launched for in `repo` and no other open pull request there
    /// carries it. A pull request from a fork has none.
    ///
    /// A marker copied into a hand-made pull request names no such issue, or names work two pull requests now claim, and
    /// either way counts as none, so the copy never draws an agent to the wrong branch.
    #[must_use]
    pub fn pr_fingerprint(&self, repo: &RepoId, pr: &OpenPullRequest) -> Option<&'a Fingerprint> {
        if pr.origin == PullRequestOrigin::Fork {
            return None;
        }
        if let Some(owned) = self.archon_worktree_of(repo, pr) {
            return Some(&owned.fingerprint);
        }
        self.own_fingerprint(repo, pr.number).or_else(|| {
            let (_, stored) = self.fingerprint_owner(repo, &Fingerprint::in_body(&pr.body)?)?;
            (!self.is_marked_elsewhere(repo, pr, stored)).then_some(stored)
        })
    }

    /// Resolves the agent carrying `pr`'s fingerprint. A pull request without one has no agent.
    #[must_use]
    pub fn pr_agent(&self, repo: &RepoId, pr: &OpenPullRequest) -> ImplementingAgent<'a> {
        self.pr_fingerprint(repo, pr)
            .map_or(ImplementingAgent::Absent, |fingerprint| self.fingerprinted_agent(fingerprint))
    }

    /// Returns the live agents labelled with `fingerprint`, in any status, `error` included. A terminal without an
    /// agent status is a shell and never counts.
    pub fn live_agents_with(&self, fingerprint: &Fingerprint) -> impl Iterator<Item = &'a TerminalInfo> {
        let fingerprint = fingerprint.as_str().to_owned();
        self.active_terminals().filter(move |t| {
            !t.status_state.is_empty() && t.labels.get(FINGERPRINT_LABEL).is_some_and(|label| *label == fingerprint)
        })
    }

    /// Returns the stalls that wait for their follow-up, less those that ended earlier in this pass.
    pub(crate) fn open_stalls(&self) -> impl Iterator<Item = &'a StalledRun> {
        let ended = &self.overlay.ended_stalls;
        self.ledger.stalled_runs.iter().filter(|stalled| !ended.contains_key(&stalled.id))
    }

    /// Returns what holds the work carrying `fingerprint` because its agent stalled. A stall whose work no longer needs
    /// the agent holds nothing.
    pub(crate) fn stall_hold(&self, fingerprint: &Fingerprint) -> Option<StallHold<'a>> {
        let mut of_work =
            self.ledger.stalled_runs.iter().filter(|stalled| stalled.run.fingerprint.as_ref() == Some(fingerprint));
        let of_stall = of_work.find_map(|stalled| match self.overlay.ended_stalls.get(&stalled.id) {
            None => (follow_up(self, stalled) != Some(StallFollowUp::End)).then_some(StallHold::Open(stalled)),
            Some(StallOutcome::SentBack) => Some(StallHold::Settling(stalled.run.stage)),
            Some(StallOutcome::Resumed | StallOutcome::Replaced | StallOutcome::Withdrawn) => None,
        });
        of_stall.or_else(|| {
            let stopped = self.snapshot.terminals.iter().find(|terminal| {
                self.overlay.stalled_terminals.contains(&terminal.address)
                    && fingerprint_of(terminal).as_ref() == Some(fingerprint)
            })?;
            AgentStage::from_label(stopped.labels.get(STAGE_LABEL)?).map(StallHold::Settling)
        })
    }

    /// Returns the board thread that asks the operator about `stalled`.
    pub(crate) fn stall_thread(&self, stalled: &'a StalledRun) -> Option<&'a str> {
        stalled.thread.as_ref().or_else(|| self.overlay.asked_stalls.get(&stalled.id)).map(String::as_str)
    }

    /// Returns the operator's answer about `stalled`, or `None` while the operator was not asked.
    pub(crate) fn stall_answer(&self, stalled: &'a StalledRun) -> Option<&'a StallAnswer> {
        let thread = self.stall_thread(stalled)?;
        Some(self.ledger.stall_answers.get(thread).unwrap_or(&StallAnswer::Unanswered))
    }

    /// Returns the wait of `stalled` on the operator, who has yet to answer about it, keeps its pull request, or sent its
    /// issue back.
    pub(crate) fn stall_with_operator(&self, stalled: &'a StalledRun) -> Option<Condition> {
        let thread = self.stall_thread(stalled)?;
        match self.stall_answer(stalled)? {
            StallAnswer::Unanswered => Some(Condition::StalledWithOperator { thread: thread.to_owned() }),
            StallAnswer::HandBack { .. } if stalled.run.stage == AgentStage::Repair => {
                Some(Condition::LeftToOperator { until: KeptUntil::PullRequestChange })
            }
            StallAnswer::HandBack { .. } => Some(Condition::LeftToOperator { until: KeptUntil::IssueReady }),
            StallAnswer::StartAgent { .. } => None,
        }
    }

    /// Resolves the agent carrying `fingerprint`, counting agents messaged earlier in this pass as busy. A branch that an
    /// archon owns never has another agent. An open stall holds the work while no agent but the stalled one carries it. The
    /// work of an issue that the operator paused reads as busy, whoever carries it.
    #[must_use]
    pub fn fingerprinted_agent(&self, fingerprint: &Fingerprint) -> ImplementingAgent<'a> {
        if self.is_paused_work(fingerprint) {
            return ImplementingAgent::Busy;
        }
        if let Some(owned) = self.ledger.archon_worktrees.iter().find(|owned| owned.fingerprint == *fingerprint) {
            return self.owning_archon(owned);
        }
        let hold = self.stall_hold(fingerprint);
        let others = self
            .live_agents_with(fingerprint)
            .filter(|terminal| !matches!(hold, Some(StallHold::Open(stalled)) if stalled.ran_in(terminal)));
        match (classify_agents(others, |t| self.is_terminal_busy(t)), hold) {
            (ImplementingAgent::Absent, Some(StallHold::Open(stalled))) => ImplementingAgent::Stalled(stalled),
            (ImplementingAgent::Absent, Some(StallHold::Settling(_))) => ImplementingAgent::Busy,
            (agent, _) => agent,
        }
    }

    fn owning_archon(&self, owned: &'a ArchonWorktree) -> ImplementingAgent<'a> {
        if self.is_barred(owned) {
            ImplementingAgent::BarredArchon(owned)
        } else if self.has_open_mail(owned) {
            ImplementingAgent::Busy
        } else {
            ImplementingAgent::Archon(owned)
        }
    }

    /// Returns whether the archon of `owned` left the machine config, or may no longer change the project.
    pub(crate) fn is_barred(&self, owned: &ArchonWorktree) -> bool {
        let configured = self.config.archons.iter().find(|archon| archon.name == owned.archon);
        !configured.is_some_and(|archon| archon.may_change(&owned.repo.to_string()))
    }

    /// Returns whether the archon that owns the branch of `owned` has mail on its pull request that it has not finished.
    fn has_open_mail(&self, owned: &ArchonWorktree) -> bool {
        let open_prs = self.project(&owned.repo).and_then(|project| project.open_prs.as_ref()).into_iter().flatten();
        let mut on_branch = open_prs.filter(|pr| is_head_of(owned, &owned.repo, pr));
        on_branch.any(|pr| {
            let key = (owned.repo.clone(), pr.number);
            self.ledger.mailed_pull_requests.contains(&key) || self.overlay.mailed_pull_requests.contains(&key)
        })
    }

    /// Returns where an agent for work carrying `fingerprint` on `branch` starts in `repo`: the checkout of `branch`
    /// whose git directory carries the fingerprint, or `None` when `branch` is checked out nowhere.
    ///
    /// # Errors
    ///
    /// Returns [`Condition::CheckedOutElsewhere`] when `branch` is checked out only without the fingerprint, where
    /// no agent may start and git refuses a second worktree.
    pub fn launch_checkout(
        &self,
        repo: &RepoId,
        fingerprint: &Fingerprint,
        branch: &str,
    ) -> Result<Option<&'a Checkout>, Condition> {
        let on_branch: Vec<&'a Checkout> =
            self.active_checkouts(repo).unwrap_or_default().into_iter().filter(|c| c.branch == branch).collect();
        if let Some(carrying) = on_branch.iter().find(|c| c.fingerprint.as_ref() == Some(fingerprint)) {
            return Ok(Some(carrying));
        }
        match on_branch.first() {
            Some(other) => Err(Condition::CheckedOutElsewhere { branch: branch.to_owned(), path: other.path.clone() }),
            None => Ok(None),
        }
    }

    /// Returns `(repo, branch)` pairs occupied by working agents or launched earlier in this pass, and those whose archon
    /// has mail it has not finished.
    #[must_use]
    pub fn busy_branches(&self) -> BTreeSet<(RepoId, String)> {
        let mut busy = self.overlay.launched_branches.clone();
        let mailed = self.ledger.archon_worktrees.iter().filter(|owned| self.has_open_mail(owned));
        busy.extend(mailed.map(|owned| (owned.repo.clone(), owned.branch.clone())));
        for project in &self.snapshot.projects {
            let Some(checkouts) = self.active_checkouts(&project.repo) else {
                continue;
            };
            let working = self.active_terminals().filter(|t| !t.status_state.is_empty() && self.is_terminal_busy(t));
            for terminal in working {
                if let Some(checkout) = innermost_checkout(&terminal.cwd, &checkouts) {
                    busy.insert((project.repo.clone(), checkout.branch.clone()));
                }
            }
        }
        busy
    }

    /// Returns when `harness` stops cooling down, from persisted ledger state or this pass's overlay, or `None` when it
    /// does not cool.
    #[must_use]
    pub fn harness_cooling_until(&self, harness: &str) -> Option<u64> {
        self.ledger.cooling_harnesses.get(harness).max(self.overlay.cooling_harnesses.get(harness)).copied()
    }

    /// Returns when `model` on `harness` stops cooling down in persisted ledger state, or `None` when it does not cool.
    #[must_use]
    pub fn model_cooling_until(&self, harness: &str, model: &str) -> Option<u64> {
        let cooling = self.ledger.cooling_models.iter().find(|((h, m), _)| h == harness && m == model);
        cooling.map(|(_, until)| *until)
    }

    /// Returns whether `harness` is cooling down.
    #[must_use]
    pub fn is_harness_cooling(&self, harness: &str) -> bool {
        self.harness_cooling_until(harness).is_some()
    }

    /// Returns whether agents are at their shared memory limit, so that none starts or takes a slot.
    #[must_use]
    pub fn agents_at_memory_limit(&self) -> bool {
        self.ledger.memory_limit_since.or(self.overlay.memory_limit_since).is_some()
    }

    /// Collects all terminal names currently in use or reserved during this pass.
    #[must_use]
    pub fn taken_terminal_names(&self) -> BTreeSet<String> {
        let mut names = self.overlay.taken_terminal_names.clone();
        for term in self.active_terminals() {
            if let Some(name) = &term.name {
                names.insert(name.clone());
            }
        }
        names
    }

    /// Returns whether `worktree_path` in `repo` has already been removed in this pass.
    #[must_use]
    pub fn is_worktree_removed(&self, repo: &RepoId, worktree_path: &Path) -> bool {
        self.overlay.removed_worktrees.contains(&(repo.clone(), worktree_path.to_path_buf()))
    }

    /// Returns whether `issue_id` in `repo` was claimed earlier in this pass.
    #[must_use]
    pub fn is_issue_claimed(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.overlay.claimed_issues.contains(&(repo.clone(), issue_id.clone()))
    }

    /// Returns whether `issue_id` in `repo` passed issue triage earlier in this pass.
    #[must_use]
    pub fn passed_triage(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.overlay.passed_triage.contains(&(repo.clone(), issue_id.clone()))
    }

    /// Returns whether issue triage sent `issue_id` in `repo` back to the maintainer earlier in this pass.
    #[must_use]
    pub fn was_sent_back(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.overlay.sent_back.contains(&(repo.clone(), issue_id.clone()))
    }

    /// Returns whether issue triage found `issue_id` in `repo` outside the triage stage earlier in this pass.
    #[must_use]
    pub fn has_left_triage_stage(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.overlay.left_triage_stage.contains(&(repo.clone(), issue_id.clone()))
    }

    /// Returns the board thread that asks the operator whether to start `issue_id` in `repo`, while it has no answer.
    #[must_use]
    pub fn open_issue_question(&self, repo: &RepoId, issue_id: &IssueId) -> Option<&str> {
        let asked_before = || self.open_issue_questions().find(|question| question.is_about(repo, issue_id));
        let asked_now = self.overlay.asked_issues.get(&(repo.clone(), issue_id.clone()));
        asked_now.or_else(|| asked_before().map(|question| &question.thread)).map(String::as_str)
    }

    /// Returns the issue questions that waited for the operator when the pass began, less those it withdrew.
    pub fn open_issue_questions(&self) -> impl Iterator<Item = &OpenIssueQuestion> {
        self.ledger
            .issue_questions
            .iter()
            .filter(|question| !self.overlay.withdrawn_questions.contains(&question.thread))
    }

    /// Returns whether `issue_id` in `repo` had an unauthorized `Ready` stage reverted earlier in this pass.
    #[must_use]
    pub fn is_issue_reverted(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.overlay.reverted_issues.contains(&(repo.clone(), issue_id.clone()))
    }

    /// Returns prior CI repair attempts recorded for `(repo, pr_number, head_sha)`.
    #[must_use]
    pub fn ci_repair_attempts(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> u32 {
        self.ledger.ci_repair_attempts.get(&(repo.clone(), pr_number, head_sha.to_owned())).copied().unwrap_or(0)
    }

    /// Returns the heads of pull request `pr_number` that an agent took back after review triage sent them back, or `None`
    /// when there are none or its current head is not sent back.
    #[must_use]
    pub fn sent_back_heads(&self, repo: &RepoId, pr_number: u64) -> Option<&'a BTreeSet<String>> {
        self.ledger.sent_back_heads.get(&(repo.clone(), pr_number))
    }

    /// Returns prior conflict hand-overs recorded for `(repo, pr_number, head_sha)`.
    #[must_use]
    pub fn conflict_repair_attempts(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> u64 {
        self.ledger.conflict_repair_attempts.get(&(repo.clone(), pr_number, head_sha.to_owned())).copied().unwrap_or(0)
    }

    /// Returns the daemon's last failure to judge `pr`'s head, or `None` when it never failed.
    #[must_use]
    pub fn failed_judgement(&self, repo: &RepoId, pr: &OpenPullRequest) -> Option<&'a FailedJudgement> {
        self.ledger.failed_judgements.get(&(repo.clone(), pr.number, pr.head_sha.clone()))
    }

    /// Returns the branch updates in `repo` whose agent has yet to hear of them.
    #[must_use]
    pub fn pending_branch_updates(&self, repo: &RepoId) -> &'a [BranchUpdate] {
        self.ledger.pending_branch_updates.get(repo).map_or(&[], Vec::as_slice)
    }

    /// Returns the `Review triage` verdict last handed to the agent on `pr`'s head.
    #[must_use]
    pub fn handed_over_verdict(&self, repo: &RepoId, pr: &OpenPullRequest) -> Option<&'a StatusVerdict> {
        self.ledger.handed_over_verdicts.get(&(repo.clone(), pr.number, pr.head_sha.clone()))
    }

    /// Returns whether `pr`'s head came from updating an approved branch, so it needs the maintainer's fresh approval:
    /// an update still unheard by the agent moved the head, or an earlier pass posted a re-approval notice for it.
    #[must_use]
    pub fn awaits_reapproval(&self, repo: &RepoId, pr: &OpenPullRequest) -> bool {
        let unheard_update = self.pending_branch_updates(repo).iter().any(|update| {
            update.pr_number == pr.number && update.prior_approval.is_maintainer() && update.old_head_sha != pr.head_sha
        });
        unheard_update || self.ledger.reapproval_heads.contains(&(repo.clone(), pr.number, pr.head_sha.clone()))
    }

    /// Counts the closes of pull request `pr_number` in `repo` that returned its issue, or 0 for a pull request the
    /// mirror did not list as open.
    #[must_use]
    pub fn returns_of(&self, repo: &RepoId, pr_number: u64) -> u64 {
        self.ledger.returns.get(&(repo.clone(), pr_number)).copied().unwrap_or(0)
    }

    /// Returns whether `repo`'s manifest enables the `[spec]` stage.
    #[must_use]
    pub fn is_spec_enabled(&self, repo: &RepoId) -> bool {
        self.project(repo).is_some_and(|project| project.spec_enabled)
    }

    /// Returns who approves `repo`'s specs on this machine.
    #[must_use]
    pub fn spec_approval(&self, repo: &RepoId) -> SpecApproval {
        let written = self.project(repo).map(|project| project.spec_approval).unwrap_or_default();
        written.on_machine(self.config.aeon.as_ref())
    }

    /// Returns the submitted spec on `(repo, issue_id)` that no implementing agent has taken over.
    #[must_use]
    pub fn awaiting_handover(&self, repo: &RepoId, issue_id: &IssueId) -> Option<&'a SubmittedSpec> {
        self.ledger.awaiting_handover.get(&(repo.clone(), issue_id.clone()))
    }

    /// Returns whether an agent closed the issue on `branch` in `repo` as already solved in its current claim episode
    /// and the branch holds no commits beyond the default branch.
    #[must_use]
    pub fn is_branch_resolved(&self, repo: &RepoId, branch: &str) -> bool {
        self.ledger.resolved_branches.contains(&(repo.clone(), branch.to_owned()))
    }

    /// Returns whether the comment under `key` was handed to an agent or skipped, in an earlier pass or this one.
    #[must_use]
    pub fn is_comment_handled(&self, key: &EffectKey) -> bool {
        self.ledger.handled_comments.contains(key) || self.overlay.handled_comments.contains(key)
    }

    /// Returns when the earliest of `repo`'s snapshot comments that still waits for its agent was created.
    #[must_use]
    pub fn pending_comment_floor(&self, repo: &RepoId) -> Option<u64> {
        self.project(repo)?
            .comments
            .as_ref()?
            .iter()
            .filter(|comment| !self.is_comment_handled(&comment_key(repo, comment)))
            .map(|comment| comment.created_at_epoch_secs)
            .min()
    }

    /// Returns the dispatch episode count for `(repo, issue_id)`.
    #[must_use]
    pub fn claim_episode(&self, repo: &RepoId, issue_id: &IssueId) -> u64 {
        self.ledger.claim_episodes.get(&(repo.clone(), issue_id.clone())).copied().unwrap_or(0)
    }

    /// Returns whether a live agent works on `issue_id` in `repo` that the daemon launched without claiming the issue.
    #[must_use]
    pub(crate) fn has_agent_without_claim(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.ledger.unclaimed_launches.contains(&(repo.clone(), issue_id.clone()))
            && self
                .issue_fingerprint(repo, issue_id)
                .is_some_and(|fingerprint| self.live_agents_with(fingerprint).next().is_some())
    }

    /// Returns the episode that the latest claim of `(repo, issue_id)` started, or `None` before the first claim.
    #[must_use]
    pub fn latest_claim_episode(&self, repo: &RepoId, issue_id: &IssueId) -> Option<u64> {
        self.claim_episode(repo, issue_id).checked_sub(1)
    }

    /// Returns the oldest approval or question the agent in `terminal` asked for and has no answer to.
    #[must_use]
    pub fn open_request(&self, terminal: &TerminalInfo) -> Option<&'a OpenRequest> {
        self.ledger.open_request_of(board_name(terminal)?)
    }

    /// Returns the news from the board the agent in `terminal` has not heard.
    #[must_use]
    pub fn letters_for(&self, terminal: &TerminalInfo) -> &'a [Letter] {
        board_name(terminal).and_then(|name| self.ledger.letters.get(name)).map_or(&[], Vec::as_slice)
    }

    /// Returns whether the agent in `terminal` waits for an answer, or for a slot to hear it in.
    #[must_use]
    pub fn awaits_answer(&self, terminal: &TerminalInfo) -> bool {
        self.open_request(terminal).is_some() || !self.letters_for(terminal).is_empty()
    }

    /// Returns whether the agent in `terminal` rests until someone else acts: it waits for an answer, for a slot to
    /// hear one in, or to be told to continue.
    #[must_use]
    pub fn is_waiting(&self, terminal: &TerminalInfo) -> bool {
        self.awaits_answer(terminal) || self.has_stop_request(terminal) || self.is_paused_agent(terminal)
    }

    /// Returns the live aeon terminal, if one is running.
    #[must_use]
    pub fn active_aeon(&self) -> Option<&'a TerminalInfo> {
        self.active_terminals().find(|t| is_aeon_terminal(t))
    }
}

/// Returns whether `owned` holds the head branch of `pr` in `repo`.
fn is_head_of(owned: &ArchonWorktree, repo: &RepoId, pr: &OpenPullRequest) -> bool {
    pr.origin == PullRequestOrigin::SameRepository && owned.repo == *repo && owned.branch == pr.head_ref
}
