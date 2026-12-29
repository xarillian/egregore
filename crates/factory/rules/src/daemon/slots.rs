//! Harness and role pool slots: which daemon agents hold one, which wait on something outside their control, and the
//! grant a message needs before it wakes an idle agent.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use crate::aeon::is_aeon_terminal;
use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::implementing_agent::{ImplementingAgent, innermost_checkout};
use crate::daemon::lint_gate::maintainer_approved;
use crate::daemon::roles::{PoolEntry, Role};
use crate::daemon::world::MODEL_LABEL;
use crate::daemon::world::{HARNESS_LABEL, LintRequirement, ProjectWorld, REPO_LABEL, STAGE_LABEL, WorldView};
use crate::daemon::{ActiveHarnessState, DaemonConfig, WaitReason, full_project_limit, harness_hold};
use crate::fingerprint::Fingerprint;
use crate::ports::{AgentStage, HeadCi, OpenPullRequest, RepoId, TerminalInfo};
use crate::triage::lints::is_lint_failure;

/// Harness slots, role pool entry slots, and per-project runs held now, updated as a reconciler grants slots and plans
/// launches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slots {
    pub(crate) harnesses: Vec<ActiveHarnessState>,
    entries: Vec<EntryUse>,
    pub(crate) repo_counts: BTreeMap<RepoId, usize>,
}

/// Slots of one harness or role pool entry in use, by what uses them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SlotCount {
    /// Slots that working or messaged agents hold.
    held: usize,
    /// Slots the dispatch forecast set aside for issues no agent runs yet.
    planned: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotClaim {
    Held,
    Planned,
}

impl SlotCount {
    const fn held(held: usize) -> Self {
        Self { held, planned: 0 }
    }

    const fn add(&mut self, claim: SlotClaim) {
        match claim {
            SlotClaim::Held => self.held += 1,
            SlotClaim::Planned => self.planned += 1,
        }
    }

    /// Returns the use of a pool with `limit` slots when none is free.
    pub(crate) fn full(self, limit: usize) -> Option<SlotUse> {
        let Self { held, planned } = self;
        (held + planned >= limit).then_some(SlotUse { held, planned, limit })
    }
}

/// Slot use of a pool that has no free slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotUse {
    pub held: usize,
    pub planned: usize,
    pub limit: usize,
}

impl fmt::Display for SlotUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { held, planned, limit } = self;
        write!(f, "{held} of {limit} held")?;
        match planned {
            0 => Ok(()),
            1 => f.write_str(", 1 planned for another issue"),
            _ => write!(f, ", {planned} planned for other issues"),
        }
    }
}

/// Live use of one role pool entry.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EntryUse {
    entry: PoolEntry,
    slots: SlotCount,
    model_cooling: bool,
}

impl Slots {
    /// Counts the slots that the agents in `world` hold.
    #[must_use]
    pub fn from_world(world: &WorldView<'_>) -> Self {
        let harnesses = world
            .config
            .harnesses
            .iter()
            .map(|pool| ActiveHarnessState {
                name: pool.name.clone(),
                slots: SlotCount::held(holders(world, &pool.name).count()),
                cooldown_active: world.is_harness_cooling(&pool.name),
            })
            .collect();
        let entries = Role::SLOT_HOLDING
            .into_iter()
            .flat_map(|role| world.config.role_pool(&role))
            .map(|entry| EntryUse {
                slots: SlotCount::held(entry_holders(world, &entry).count()),
                model_cooling: world.is_model_cooling(&entry.harness, &entry.model),
                entry,
            })
            .collect();
        Self { harnesses, entries, repo_counts: world.active_runs_by_repo() }
    }

    /// Delivers `purpose` to the agent in `terminal`: at once to an agent that already holds its slot, once granted
    /// one to a resting agent, and as a held message for a later pass when no slot is free.
    pub(crate) fn deliver(
        &mut self,
        world: &WorldView<'_>,
        terminal: &TerminalInfo,
        purpose: MessagePurpose,
    ) -> Intent {
        let granted = if world.holds_slot(terminal) { Ok(()) } else { self.grant(world, terminal) };
        match granted {
            Ok(()) => Intent::message_agent(purpose, terminal.address.clone()),
            Err(reason) => Intent::hold_message(&terminal.address, &purpose, &reason),
        }
    }

    /// Gives `terminal` a slot on its own harness and its own role pool entry before the daemon messages it.
    ///
    /// A terminal the daemon did not launch, or one whose harness has left the config, takes no slot and is always
    /// granted. One whose entry has left its role's pool is granted on the harness alone. A grant never moves an agent
    /// to another entry, because the message wakes the same process on the same harness and model.
    ///
    /// # Errors
    ///
    /// Returns why the message has to wait: the project already runs its `max_concurrent`, the harness is full or
    /// cooling down, or the agent's entry is full or its model is cooling down. Nothing is taken then.
    fn grant(&mut self, world: &WorldView<'_>, terminal: &TerminalInfo) -> Result<(), HoldReason> {
        let Some(pool) = terminal.labels.get(HARNESS_LABEL).and_then(|h| world.config.harness(h)) else {
            return Ok(());
        };
        let repo = terminal.labels.get(REPO_LABEL).and_then(|slug| RepoId::parse(slug).ok());
        if let Some(limit) = repo.as_ref().and_then(|repo| full_project_limit(world.config, &self.repo_counts, repo)) {
            return Err(HoldReason::ProjectFull { limit });
        }
        if let Some(reason) = harness_hold(world.config, &self.harnesses, pool, world.snapshot.current_hour) {
            return Err(reason);
        }
        let entry = self.entries.iter().position(|used| used.entry.runs(terminal));
        if let Some(reason) =
            entry.and_then(|index| self.entries[index].hold(world.config, world.snapshot.current_hour))
        {
            return Err(reason);
        }
        self.hold(SlotClaim::Held, &pool.name, entry, repo.as_ref());
        Ok(())
    }

    /// Decides how work carrying `fingerprint` on `branch` reaches its agent: a delivery to a ready agent, a launch in
    /// the checkout of `branch` carrying the fingerprint on a free `implementation` entry when no agent is alive, a wait
    /// when no entry is free, the agent stopped on an error, or `branch` is checked out without the fingerprint, or
    /// nothing while the agent is busy or `branch` is checked out nowhere.
    pub(crate) fn hand_over<'a>(
        &mut self,
        world: &WorldView<'a>,
        repo: &RepoId,
        fingerprint: &Fingerprint,
        branch: &str,
    ) -> Option<BranchHandover<'a>> {
        match world.fingerprinted_agent(fingerprint) {
            ImplementingAgent::Ready(terminal) => Some(BranchHandover::Deliver(terminal)),
            ImplementingAgent::Absent => {
                let checkout = match world.launch_checkout(repo, fingerprint, branch) {
                    Ok(checkout) => checkout?.path.clone(),
                    Err(reason) => return Some(BranchHandover::Wait(reason)),
                };
                Some(match self.take(world, Role::Implementation, repo) {
                    Ok(entry) => BranchHandover::Launch(checkout, entry),
                    Err(reason) => BranchHandover::Wait(reason),
                })
            }
            ImplementingAgent::Errored(terminal) => {
                Some(BranchHandover::Wait(WaitReason::AgentErrored { terminal: terminal.address.clone() }))
            }
            ImplementingAgent::Busy => None,
        }
    }

    /// Picks the first entry in `role`'s pool that can take work in `repo` now, and holds its slot.
    ///
    /// # Errors
    ///
    /// Returns why the work waits: the project already runs its `max_concurrent`, or every entry was skipped.
    pub(crate) fn take(&mut self, world: &WorldView<'_>, role: Role, repo: &RepoId) -> Result<PoolEntry, WaitReason> {
        if let Some(limit) = full_project_limit(world.config, &self.repo_counts, repo) {
            return Err(WaitReason::ProjectFull { limit });
        }
        let index = self.pick_index(world.config, role, world.snapshot.current_hour)?;
        let entry = self.entries[index].entry.clone();
        self.hold(SlotClaim::Held, &entry.harness, Some(index), Some(repo));
        Ok(entry)
    }

    /// Returns the first entry in `role`'s pool that can take work at `hour`, holding nothing.
    ///
    /// # Errors
    ///
    /// Returns [`WaitReason::NoFreeSlot`] naming every entry, in pool order, and why it was skipped.
    pub(crate) fn pick(&self, config: &DaemonConfig, role: Role, hour: u8) -> Result<PoolEntry, WaitReason> {
        self.pick_index(config, role, hour).map(|index| self.entries[index].entry.clone())
    }

    /// Sets aside a slot on `entry`, its harness, and a run in `repo` for an issue the dispatch forecast plans to launch.
    pub(crate) fn occupy(&mut self, entry: &PoolEntry, repo: &RepoId) {
        let index = self.entries.iter().position(|used| &used.entry == entry);
        self.hold(SlotClaim::Planned, &entry.harness, index, Some(repo));
    }

    fn pick_index(&self, config: &DaemonConfig, role: Role, hour: u8) -> Result<usize, WaitReason> {
        let mut skipped = Vec::new();
        for (index, used) in self.entries.iter().enumerate().filter(|(_, used)| used.entry.role == role) {
            match self.entry_hold(config, used, hour) {
                None => return Ok(index),
                Some(reason) => skipped.push(SkippedEntry { entry: used.entry.label(), reason }),
            }
        }
        Err(WaitReason::NoFreeSlot { role, skipped })
    }

    fn entry_hold(&self, config: &DaemonConfig, used: &EntryUse, hour: u8) -> Option<HoldReason> {
        config
            .harness(&used.entry.harness)
            .and_then(|pool| harness_hold(config, &self.harnesses, pool, hour))
            .or_else(|| used.hold(config, hour))
    }

    /// Counts one more slot under `claim` on `harness` and on the entry at `entry`, and one more run in `repo`.
    fn hold(&mut self, claim: SlotClaim, harness: &str, entry: Option<usize>, repo: Option<&RepoId>) {
        if let Some(state) = self.harnesses.iter_mut().find(|state| state.name == harness) {
            state.slots.add(claim);
        }
        if let Some(used) = entry.and_then(|index| self.entries.get_mut(index)) {
            used.slots.add(claim);
        }
        if let Some(repo) = repo {
            *self.repo_counts.entry(repo.clone()).or_insert(0) += 1;
        }
    }
}

impl EntryUse {
    /// Returns why this entry takes no more work at `hour`: its model cools down, or its slots are all held or planned.
    fn hold(&self, config: &DaemonConfig, hour: u8) -> Option<HoldReason> {
        let entry = &self.entry;
        let limit = entry.slot_limit(config.schedule, hour);
        if self.model_cooling {
            Some(HoldReason::ModelCooling { harness: entry.harness.clone(), model: entry.model.clone() })
        } else {
            self.slots.full(limit).map(|slots| HoldReason::RoleFull {
                role: entry.role.clone(),
                entry: entry.label(),
                slots,
            })
        }
    }
}

/// How work on a branch reaches its implementing agent.
pub(crate) enum BranchHandover<'a> {
    /// Deliver the work to the ready agent in this terminal through [`Slots::deliver`].
    Deliver(&'a TerminalInfo),
    /// Launch an agent in this checkout on this `implementation` entry.
    Launch(PathBuf, PoolEntry),
    /// Wait for a later pass, since no `implementation` entry is free or the agent stopped on an error.
    Wait(WaitReason),
}

/// Why a message to an idle agent, or a launch on one role pool entry, waits for a later pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldReason {
    HarnessFull { harness: String, slots: SlotUse },
    HarnessCooling { harness: String },
    RoleFull { role: Role, entry: String, slots: SlotUse },
    ModelCooling { harness: String, model: String },
    ProjectFull { limit: usize },
}

impl fmt::Display for HoldReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HarnessFull { harness, slots } => write!(f, "no free {harness} slot ({slots})"),
            Self::HarnessCooling { harness } => write!(f, "{harness} is cooling down after a rate limit"),
            Self::RoleFull { role, entry, slots } => write!(f, "no free {role} slot on {entry} ({slots})"),
            Self::ModelCooling { harness, model } => write!(f, "{harness}/{model} is cooling down after a rate limit"),
            Self::ProjectFull { limit } => write!(f, "project already runs its max_concurrent of {limit}"),
        }
    }
}

/// A role pool entry passed over while picking a slot, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedEntry {
    /// The entry's `harness/model` label.
    pub entry: String,
    pub reason: HoldReason,
}

impl fmt::Display for SkippedEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.reason {
            HoldReason::RoleFull { slots, .. } => write!(f, "{} ({slots})", self.entry),
            reason @ (HoldReason::HarnessFull { .. }
            | HoldReason::HarnessCooling { .. }
            | HoldReason::ModelCooling { .. }
            | HoldReason::ProjectFull { .. }) => write!(f, "{} ({reason})", self.entry),
        }
    }
}

/// What an idle implementing or repair agent with an open pull request waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitingOn {
    Ci,
    ReviewTriage,
    Lints,
    Maintainer,
}

impl fmt::Display for WaitingOn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ci => "CI",
            Self::ReviewTriage => "review triage",
            Self::Lints => "Lints",
            Self::Maintainer => "the maintainer",
        })
    }
}

/// Returns what `terminal` waits on, or `None` unless it is an idle or done implementing or repair agent whose branch
/// has an open pull request.
///
/// Failed CI with repair attempts left counts as waiting on CI, because the daemon's repair follows once the failure
/// settles.
#[must_use]
pub fn waiting_on(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<WaitingOn> {
    let label = |key: &str| terminal.labels.get(key).map(String::as_str);
    label(HARNESS_LABEL)?;
    let pursues_a_pull_request =
        [AgentStage::Implement, AgentStage::Repair].iter().any(|stage| label(STAGE_LABEL) == Some(stage.as_str()));
    if !pursues_a_pull_request || !matches!(terminal.status_state.as_str(), "idle" | "done") {
        return None;
    }
    let repo = RepoId::parse(label(REPO_LABEL)?).ok()?;
    let checkouts = world.active_checkouts(&repo)?;
    let branch = &innermost_checkout(&terminal.cwd, &checkouts)?.branch;
    let project = world.project(&repo)?;
    let pr = project.open_prs.as_ref()?.iter().find(|pr| &pr.head_ref == branch)?;
    Some(classify(world, project, pr))
}

fn classify(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> WaitingOn {
    // A repair of failed lints or failed CI is the agent's, until the head's attempts run out.
    let repair = || {
        let attempts = world.ci_repair_attempts(&project.repo, pr.number, &pr.head_sha);
        if attempts < project.ci.max_repair_attempts { WaitingOn::Ci } else { WaitingOn::Maintainer }
    };
    match &pr.ci {
        HeadCi::Unfinished => WaitingOn::Ci,
        HeadCi::Failed(_) => repair(),
        HeadCi::Passed | HeadCi::Other(_) => match project.uncleared_lints(pr) {
            Some(status) if is_lint_failure(&status.verdict) => repair(),
            Some(_) => WaitingOn::Maintainer,
            None => after_lints(project, pr),
        },
    }
}

/// Returns what a pull request whose CI passed and whose lints hold nothing up waits on.
fn after_lints(project: &ProjectWorld, pr: &OpenPullRequest) -> WaitingOn {
    match &pr.review_triage {
        None => WaitingOn::ReviewTriage,
        Some(verdict) if verdict.state == "pending" => WaitingOn::ReviewTriage,
        Some(verdict)
            if verdict.passed()
                && pr.lints.is_none()
                && project.lints == LintRequirement::Required
                && !maintainer_approved(pr, project.forge, &project.maintainer) =>
        {
            WaitingOn::Lints
        }
        Some(_) => WaitingOn::Maintainer,
    }
}

/// One configured harness's slot limit at this hour, the agents holding its slots, and whether it cools down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessSlots {
    pub harness: String,
    pub limit: usize,
    /// Terminal addresses of the agents holding a slot.
    pub holders: Vec<String>,
    pub cooling: bool,
}

/// Returns the slots of every configured harness, in config order.
#[must_use]
pub fn harness_slots(world: &WorldView<'_>) -> Vec<HarnessSlots> {
    world
        .config
        .harnesses
        .iter()
        .map(|pool| HarnessSlots {
            harness: pool.name.clone(),
            limit: pool.slot_limit(world.config.schedule, world.snapshot.current_hour),
            holders: holders(world, &pool.name).map(|t| t.address.clone()).collect(),
            cooling: world.is_harness_cooling(&pool.name),
        })
        .collect()
}

/// One line of role slot use: a pool entry's limit at this hour and the agents holding it, or the live aeon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoleSlots {
    Entry {
        role: Role,
        /// The entry's `harness/model` label.
        entry: String,
        limit: usize,
        /// Terminal addresses of the agents holding a slot on the entry.
        holders: Vec<String>,
        /// Whether the entry's harness or model is cooling down.
        cooling: bool,
        /// Whether the entry stands in for a harness pool because the role has no `[[role_slots]]`.
        implicit: bool,
    },
    /// The live aeon, which holds no harness slot.
    Aeon { terminal: String, model: Option<String> },
}

/// Returns slot use per role: every `spec` and `implementation` entry in pool order, then the live aeon, if any.
#[must_use]
pub fn role_slots(world: &WorldView<'_>) -> Vec<RoleSlots> {
    let entries = Role::SLOT_HOLDING.into_iter().flat_map(|role| world.config.role_pool(&role)).map(|entry| {
        let label = entry.label();
        let limit = entry.slot_limit(world.config.schedule, world.snapshot.current_hour);
        let holders = entry_holders(world, &entry).map(|t| t.address.clone()).collect();
        let cooling = world.is_harness_cooling(&entry.harness) || world.is_model_cooling(&entry.harness, &entry.model);
        RoleSlots::Entry { role: entry.role, entry: label, limit, holders, cooling, implicit: entry.implicit }
    });
    let aeon = world
        .active_terminals()
        .find(|t| is_aeon_terminal(t))
        .map(|t| RoleSlots::Aeon { terminal: t.address.clone(), model: t.labels.get(MODEL_LABEL).cloned() });
    entries.chain(aeon).collect()
}

fn holders<'w, 'a>(world: &'w WorldView<'a>, harness: &'w str) -> impl Iterator<Item = &'a TerminalInfo> + 'w {
    world
        .active_terminals()
        .filter(move |t| world.holds_slot(t) && t.labels.get(HARNESS_LABEL).is_some_and(|h| h == harness))
}

fn entry_holders<'w, 'a>(
    world: &'w WorldView<'a>,
    entry: &'w PoolEntry,
) -> impl Iterator<Item = &'a TerminalInfo> + 'w {
    world.active_terminals().filter(move |t| world.holds_slot(t) && entry.runs(t))
}

#[cfg(test)]
mod tests {
    use crate::daemon::world::LintRequirement;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{
        HarnessSlots, HoldReason, RoleSlots, SkippedEntry, SlotUse, Slots, WaitingOn, harness_slots, role_slots,
        waiting_on,
    };
    use crate::aeon::{AEON_ROLE_LABEL, AEON_ROLE_VALUE};
    use crate::config::{AutoMergeMode, ForgeKind, TrackerKind};
    use crate::daemon::reconciler::forecast_dispatch;
    use crate::daemon::roles::Role;
    use crate::daemon::world::{
        HARNESS_LABEL, LedgerSnapshot, MODEL_LABEL, Observed, PassOverlay, ProjectWorld, REPO_LABEL, STAGE_LABEL,
        WorldDiff, WorldSnapshot, WorldView,
    };
    use crate::daemon::{DaemonConfig, DispatchForecast, QueuedIssue, WaitReason, WaitingIssue};
    use crate::labels::Priority;
    use crate::ports::Mergeability;
    use crate::ports::{
        Checkout, CiFailure, HeadCi, IssueId, OpenPullRequest, RepoId, StatusVerdict, TerminalActivity, TerminalInfo,
    };

    const BRANCH: &str = "egregore/issue-5";
    const WORKTREE: &str = "/repo/.agents/worktrees/issue-5";

    fn green() -> RepoId {
        RepoId::parse("acme/green").expect("repo")
    }

    fn config(slots: usize) -> DaemonConfig {
        DaemonConfig::parse(&format!(
            "\n[harnesses.claude]\ndaytime_slots = {slots}\n\
             nighttime_slots = {slots}\n"
        ))
        .expect("config")
    }

    fn agent(address: &str, stage: &str, status: &str) -> TerminalInfo {
        TerminalInfo {
            address: address.to_owned(),
            name: None,
            cwd: PathBuf::from(WORKTREE),
            status_state: status.to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), green().to_string()),
                (STAGE_LABEL.to_owned(), stage.to_owned()),
            ]),
            activity: TerminalActivity::default(),
        }
    }

    fn on_harness(address: &str, harness: Option<&str>, status: &str) -> TerminalInfo {
        let mut terminal = agent(address, "implement", status);
        terminal.labels.remove(HARNESS_LABEL);
        if let Some(harness) = harness {
            terminal.labels.insert(HARNESS_LABEL.to_owned(), harness.to_owned());
        }
        terminal
    }

    fn pull_request(ci: HeadCi, triage: Option<&str>) -> OpenPullRequest {
        OpenPullRequest {
            lints: None,
            number: 50,
            approval: crate::ports::Approval::None,
            title: "Fix 5".to_owned(),
            head_sha: "sha-50".to_owned(),
            head_ref: BRANCH.to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci,
            review_triage: triage.map(|state| StatusVerdict {
                state: state.to_owned(),
                description: String::new(),
                creator: Some("github-actions[bot]".to_owned()),
            }),
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            unresolved_threads: false,
        }
    }

    fn failed() -> HeadCi {
        HeadCi::Failed(CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: String::new(),
            run_id: None,
            failed_at_epoch_secs: 100,
            has_newer_run: false,
        })
    }

    /// One project, its live terminals, and the ledger, as a pass sees them.
    struct World {
        config: DaemonConfig,
        snapshot: WorldSnapshot,
        diff: WorldDiff,
        ledger: LedgerSnapshot,
        overlay: PassOverlay,
    }

    impl World {
        fn new(config: DaemonConfig, open_prs: Vec<OpenPullRequest>, terminals: Vec<TerminalInfo>) -> Self {
            let project = ProjectWorld {
                lint_reports: Observed::Fresh(Default::default()),
                lints: LintRequirement::NotRequired,
                repo: green(),
                spec_enabled: false,
                ci: crate::config::CiConfig::default(),
                triage_on_fail: crate::config::TriageOnFail::default(),
                auto_merge: AutoMergeMode::Off,
                default_branch: "main".to_owned(),
                forge: ForgeKind::GitHub,
                tracker: TrackerKind::GitHub,
                maintainer: "acme".to_owned(),
                default_branch_failure: Observed::Fresh(None),
                issues: Observed::Fresh(Vec::new()),
                closed_issues: Observed::Fresh(Vec::new()),
                open_prs: Observed::Fresh(open_prs),
                closed_prs: Observed::Fresh(Vec::new()),
                worktrees: Observed::Fresh(Vec::new()),
                checkouts: Observed::Fresh(vec![Checkout {
                    path: PathBuf::from(WORKTREE),
                    branch: BRANCH.to_owned(),
                    head: "h".to_owned(),
                    fingerprint: None,
                }]),
                comments: Observed::Fresh(Vec::new()),
                stacked_prs: Observed::Skipped,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
                triage_statuses: Observed::Skipped,
            };
            Self {
                config,
                snapshot: WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: 1_000 },
                diff: WorldDiff::default(),
                ledger: LedgerSnapshot::default(),
                overlay: PassOverlay::default(),
            }
        }

        fn view(&self) -> WorldView<'_> {
            WorldView {
                config: &self.config,
                snapshot: &self.snapshot,
                diff: &self.diff,
                ledger: &self.ledger,
                overlay: &self.overlay,
            }
        }

        fn terminal(&self, address: &str) -> &TerminalInfo {
            self.snapshot.terminals.iter().find(|t| t.address == address).expect("terminal")
        }

        fn waiting_on(&self, address: &str) -> Option<WaitingOn> {
            waiting_on(&self.view(), self.terminal(address))
        }
    }

    #[test]
    fn a_grant_takes_the_last_free_slot_and_the_next_one_is_held() {
        // Setup
        let world = World::new(
            config(2),
            Vec::new(),
            vec![agent("t1", "implement", "working"), agent("t2", "implement", "idle"), agent("t3", "repair", "done")],
        );
        let mut slots = Slots::from_world(&world.view());

        // Execute
        let last = slots.grant(&world.view(), world.terminal("t2"));
        let over = slots.grant(&world.view(), world.terminal("t3"));

        // Assert
        assert_eq!(last, Ok(()));
        assert_eq!(
            over,
            Err(HoldReason::HarnessFull {
                harness: "claude".to_owned(),
                slots: SlotUse { held: 2, planned: 0, limit: 2 }
            })
        );
    }

    #[test]
    fn a_terminal_outside_the_daemon_or_on_a_harness_gone_from_the_config_is_granted_without_a_slot() {
        let world = World::new(
            config(1),
            Vec::new(),
            vec![
                on_harness("t-shell", None, "idle"),
                on_harness("t-codex", Some("codex"), "idle"),
                agent("t1", "implement", "idle"),
                agent("t2", "implement", "idle"),
            ],
        );
        let mut slots = Slots::from_world(&world.view());

        assert_eq!(slots.grant(&world.view(), world.terminal("t-shell")), Ok(()));
        assert_eq!(slots.grant(&world.view(), world.terminal("t-codex")), Ok(()));
        assert_eq!(slots.grant(&world.view(), world.terminal("t1")), Ok(()), "the free slot is still free");
        assert!(slots.grant(&world.view(), world.terminal("t2")).is_err());
    }

    #[test]
    fn a_cooling_harness_holds_the_message_whatever_its_free_slots() {
        let mut world = World::new(config(3), Vec::new(), vec![agent("t1", "implement", "idle")]);
        world.ledger.cooling_harnesses.insert("claude".to_owned());
        let mut slots = Slots::from_world(&world.view());

        let held = slots.grant(&world.view(), world.terminal("t1"));

        assert_eq!(held, Err(HoldReason::HarnessCooling { harness: "claude".to_owned() }));
    }

    #[test]
    fn a_project_at_its_max_concurrent_holds_the_message_even_with_a_free_harness_slot() {
        let mut cfg = config(3);
        cfg.projects = DaemonConfig::parse("[projects.\"acme/green\"]\npath = \"/repo\"\nmax_concurrent = 1\n")
            .expect("projects")
            .projects;
        let world =
            World::new(cfg, Vec::new(), vec![agent("t1", "implement", "working"), agent("t2", "implement", "idle")]);
        let mut slots = Slots::from_world(&world.view());

        let held = slots.grant(&world.view(), world.terminal("t2"));

        assert_eq!(held, Err(HoldReason::ProjectFull { limit: 1 }));
    }

    #[test]
    fn hold_reasons_read_as_why_the_message_waits() {
        // Setup
        let full =
            HoldReason::HarnessFull { harness: "claude".to_owned(), slots: SlotUse { held: 2, planned: 0, limit: 2 } };
        let cooling = HoldReason::HarnessCooling { harness: "claude".to_owned() };
        let project = HoldReason::ProjectFull { limit: 1 };

        // Execute
        let read = [full, cooling, project].map(|reason| reason.to_string());

        // Assert
        assert_eq!(
            read,
            [
                "no free claude slot (2 of 2 held)",
                "claude is cooling down after a rate limit",
                "project already runs its max_concurrent of 1",
            ]
        );
    }

    #[test]
    fn slot_use_counts_planned_slots_apart_from_held_ones() {
        // Setup
        let uses = [(2, 0), (1, 1), (0, 2)].map(|(held, planned)| SlotUse { held, planned, limit: 2 });

        // Execute
        let read = uses.map(|slots| slots.to_string());

        // Assert
        assert_eq!(
            read,
            ["2 of 2 held", "1 of 2 held, 1 planned for another issue", "0 of 2 held, 2 planned for other issues",]
        );
    }

    #[test]
    fn an_issue_behind_a_working_agent_and_a_planned_issue_waits_with_one_slot_held_and_one_planned() {
        // Setup
        let two_slots = |toml: &str| {
            let mut world =
                World::new(pools(toml), Vec::new(), vec![on_entry("t1", "implement", "pi", "qwen", "working")]);
            world.snapshot.projects[0].issues = Observed::Fresh(vec![ready(8), ready(9)]);
            world
        };
        let full_harness = two_slots(&PI_ONLY.replace("daytime_slots = 1", "daytime_slots = 2"));
        let full_role = two_slots(&PI_ONLY.replace("daytime_slots = 1", "daytime_slots = 3"));

        // Execute
        let waits = [full_harness, full_role].map(|world| world.forecast().waiting);

        // Assert
        let slots = SlotUse { held: 1, planned: 1, limit: 2 };
        let harness = HoldReason::HarnessFull { harness: "pi".to_owned(), slots };
        let role = HoldReason::RoleFull { role: Role::Implementation, entry: "pi/qwen".to_owned(), slots };
        let expected = [harness, role].map(|reason| {
            let skipped = vec![skipped("pi/qwen", reason)];
            vec![WaitingIssue {
                issue: ready(9),
                reason: WaitReason::NoFreeSlot { role: Role::Implementation, skipped },
            }]
        });
        assert_eq!(waits, expected);
    }

    #[test]
    fn an_idle_agent_whose_pull_request_runs_ci_waits_on_ci() {
        let world =
            World::new(config(1), vec![pull_request(HeadCi::Unfinished, None)], vec![agent("t5", "implement", "idle")]);

        assert_eq!(world.waiting_on("t5"), Some(WaitingOn::Ci));
    }

    #[test]
    fn failed_ci_waits_on_the_daemons_repair_until_the_attempts_run_out() {
        let mut world = World::new(config(1), vec![pull_request(failed(), None)], vec![agent("t5", "repair", "done")]);
        assert_eq!(world.waiting_on("t5"), Some(WaitingOn::Ci));

        world.ledger.ci_repair_attempts.insert((green(), 50, "sha-50".to_owned()), 2);

        assert_eq!(world.waiting_on("t5"), Some(WaitingOn::Maintainer));
    }

    #[test]
    fn passing_ci_waits_on_review_triage_until_its_verdict_is_final_and_then_on_the_maintainer() {
        let verdict = |triage| {
            World::new(config(1), vec![pull_request(HeadCi::Passed, triage)], vec![agent("t5", "implement", "idle")])
                .waiting_on("t5")
        };

        assert_eq!(verdict(None), Some(WaitingOn::ReviewTriage));
        assert_eq!(verdict(Some("pending")), Some(WaitingOn::ReviewTriage));
        assert_eq!(verdict(Some("failure")), Some(WaitingOn::Maintainer));
        assert_eq!(verdict(Some("success")), Some(WaitingOn::Maintainer));
    }

    #[test]
    fn a_working_agent_a_spec_agent_and_an_agent_without_an_open_pull_request_wait_on_nothing() {
        let with_pr = World::new(
            config(1),
            vec![pull_request(HeadCi::Unfinished, None)],
            vec![
                agent("t-working", "implement", "working"),
                agent("t-spec", "spec", "done"),
                on_harness("t-hand", None, "idle"),
            ],
        );
        let without_pr = World::new(config(1), Vec::new(), vec![agent("t5", "implement", "idle")]);

        assert_eq!(with_pr.waiting_on("t-working"), None);
        assert_eq!(with_pr.waiting_on("t-spec"), None);
        assert_eq!(
            with_pr.waiting_on("t-hand"),
            None,
            "an agent outside the daemon waits on nothing the daemon tracks"
        );
        assert_eq!(without_pr.waiting_on("t5"), None);
    }

    #[test]
    fn what_an_agent_waits_on_reads_as_a_noun() {
        let named: Vec<String> =
            [WaitingOn::Ci, WaitingOn::ReviewTriage, WaitingOn::Maintainer].iter().map(ToString::to_string).collect();

        assert_eq!(named, ["CI", "review triage", "the maintainer"]);
    }

    #[test]
    fn harness_slots_name_the_working_and_messaged_agents_and_a_cooldown() {
        let mut world = World::new(
            config(2),
            Vec::new(),
            vec![
                agent("t1", "implement", "working"),
                agent("t2", "implement", "idle"),
                agent("t3", "repair", "done"),
                on_harness("t-codex", Some("codex"), "working"),
            ],
        );
        world.overlay.message_terminal("t3");
        world.ledger.cooling_harnesses.insert("claude".to_owned());

        let slots = harness_slots(&world.view());

        assert_eq!(
            slots,
            [HarnessSlots {
                harness: "claude".to_owned(),
                limit: 2,
                holders: vec!["t1".to_owned(), "t3".to_owned()],
                cooling: true,
            }]
        );
    }

    const CLAUDE_POOLS: &str = r#"
[harnesses.claude]
daytime_slots = 3
nighttime_slots = 3
default_model = "sonnet"

[harnesses.pi]
daytime_slots = 1
nighttime_slots = 1
default_model = "qwen"

[[role_slots]]
role = "spec"
harness = "claude"
model = "fable"
daytime_slots = 1
nighttime_slots = 1

[[role_slots]]
role = "implementation"
harness = "claude"
daytime_slots = 1
nighttime_slots = 1

[[role_slots]]
role = "implementation"
harness = "pi"
daytime_slots = 1
nighttime_slots = 1
"#;

    const PI_ONLY: &str = r#"
[harnesses.pi]
daytime_slots = 1
nighttime_slots = 2
default_model = "qwen"

[[role_slots]]
role = "implementation"
harness = "pi"
daytime_slots = 2
nighttime_slots = 2

[[role_slots]]
role = "spec"
harness = "pi"
daytime_slots = 1
nighttime_slots = 1
"#;

    fn pools(toml: &str) -> DaemonConfig {
        DaemonConfig::parse(toml).expect("config")
    }

    fn on_entry(address: &str, stage: &str, harness: &str, model: &str, status: &str) -> TerminalInfo {
        let mut terminal = agent(address, stage, status);
        terminal.labels.insert(HARNESS_LABEL.to_owned(), harness.to_owned());
        terminal.labels.insert(MODEL_LABEL.to_owned(), model.to_owned());
        terminal
    }

    fn ready(number: u64) -> QueuedIssue {
        QueuedIssue {
            repo: green(),
            issue_id: IssueId::GitHub(number),
            stage: TrackerKind::GitHub.pickup_stage(),
            title: format!("Issue {number}"),
            priority: Priority::P2,
            issue_type: None,
            labels: Vec::new(),
            created_at: "2026-12-07T00:00:00Z".to_owned(),
            branch_hint: None,
            open_blockers: Vec::new(),
            stage_actor: None,
            previous_stage: None,
            label_actors: Vec::new(),
        }
    }

    impl World {
        fn with_ready_issue(mut self, number: u64) -> Self {
            self.snapshot.projects[0].issues = Observed::Fresh(vec![ready(number)]);
            self
        }

        fn with_spec_stage(mut self) -> Self {
            self.snapshot.projects[0].spec_enabled = true;
            self
        }

        fn forecast(&self) -> DispatchForecast {
            forecast_dispatch(&self.view())
        }

        fn grant(&self, address: &str) -> Result<(), HoldReason> {
            Slots::from_world(&self.view()).grant(&self.view(), self.terminal(address))
        }
    }

    fn only_wait(forecast: &DispatchForecast) -> &WaitReason {
        assert!(forecast.dispatched.is_empty(), "{forecast:?}");
        let [waiting] = forecast.waiting.as_slice() else {
            panic!("expected one waiting issue, got {forecast:?}");
        };
        &waiting.reason
    }

    fn skipped(entry: &str, reason: HoldReason) -> SkippedEntry {
        SkippedEntry { entry: entry.to_owned(), reason }
    }

    fn role_full(role: Role, entry: &str, held: usize, limit: usize) -> HoldReason {
        HoldReason::RoleFull { role, entry: entry.to_owned(), slots: SlotUse { held, planned: 0, limit } }
    }

    fn pi_full() -> HoldReason {
        HoldReason::HarnessFull { harness: "pi".to_owned(), slots: SlotUse { held: 1, planned: 0, limit: 1 } }
    }

    #[test]
    fn a_ready_issue_waits_for_a_full_implementation_pool_while_the_spec_pool_has_a_slot_on_the_same_harness() {
        let mut world = World::new(
            pools(CLAUDE_POOLS),
            Vec::new(),
            vec![on_entry("t1", "implement", "claude", "sonnet", "working")],
        )
        .with_ready_issue(8);
        world.ledger.cooling_harnesses.insert("pi".to_owned());

        let forecast = world.forecast();

        assert_eq!(
            only_wait(&forecast),
            &WaitReason::NoFreeSlot {
                role: Role::Implementation,
                skipped: vec![
                    skipped("claude/sonnet", role_full(Role::Implementation, "claude/sonnet", 1, 1)),
                    skipped("pi/qwen", HoldReason::HarnessCooling { harness: "pi".to_owned() }),
                ],
            }
        );
    }

    #[test]
    fn a_ready_issue_in_a_spec_project_launches_on_the_spec_pool() {
        let world = World::new(
            pools(CLAUDE_POOLS),
            Vec::new(),
            vec![on_entry("t1", "implement", "claude", "sonnet", "working")],
        )
        .with_ready_issue(8)
        .with_spec_stage();

        let forecast = world.forecast();

        let launched: Vec<(Role, String)> =
            forecast.dispatched.iter().map(|plan| (plan.entry.role.clone(), plan.entry.label())).collect();
        assert_eq!(launched, [(Role::Spec, "claude/fable".to_owned())]);
    }

    #[test]
    fn a_harness_with_one_slot_runs_one_agent_whatever_its_role_pools_add_up_to() {
        let busy = || {
            vec![
                on_entry("t1", "implement", "pi", "qwen", "working"),
                on_entry("t2", "implement", "pi", "qwen", "idle"),
            ]
        };
        let implementation = World::new(pools(PI_ONLY), Vec::new(), busy()).with_ready_issue(8);
        let spec = World::new(pools(PI_ONLY), Vec::new(), busy()).with_ready_issue(9).with_spec_stage();

        assert_eq!(
            only_wait(&implementation.forecast()),
            &WaitReason::NoFreeSlot { role: Role::Implementation, skipped: vec![skipped("pi/qwen", pi_full())] }
        );
        assert_eq!(
            only_wait(&spec.forecast()),
            &WaitReason::NoFreeSlot { role: Role::Spec, skipped: vec![skipped("pi/qwen", pi_full())] }
        );
        assert_eq!(implementation.grant("t2"), Err(pi_full()), "a message waits on the harness ceiling too");
    }

    #[test]
    fn a_message_needs_room_on_the_agents_own_role_entry_while_another_roles_entry_has_some() {
        let world = World::new(
            pools(CLAUDE_POOLS),
            Vec::new(),
            vec![
                on_entry("t1", "repair", "claude", "sonnet", "working"),
                on_entry("t2", "implement", "claude", "sonnet", "idle"),
            ],
        );

        let held = world.grant("t2");

        assert_eq!(held, Err(role_full(Role::Implementation, "claude/sonnet", 1, 1)));
    }

    #[test]
    fn a_spec_agents_message_needs_room_on_its_spec_entry() {
        let world = World::new(
            pools(CLAUDE_POOLS),
            Vec::new(),
            vec![
                on_entry("t1", "spec", "claude", "fable", "working"),
                on_entry("t2", "spec", "claude", "fable", "idle"),
            ],
        );

        let held = world.grant("t2");

        assert_eq!(held, Err(role_full(Role::Spec, "claude/fable", 1, 1)));
    }

    #[test]
    fn a_message_to_an_agent_whose_model_cools_down_waits() {
        let mut world =
            World::new(pools(CLAUDE_POOLS), Vec::new(), vec![on_entry("t1", "implement", "claude", "sonnet", "idle")]);
        world.ledger.cooling_models.insert(("claude".to_owned(), "sonnet".to_owned()));

        let held = world.grant("t1");

        assert_eq!(held, Err(HoldReason::ModelCooling { harness: "claude".to_owned(), model: "sonnet".to_owned() }));
    }

    #[test]
    fn an_agent_whose_entry_left_its_role_pool_is_granted_on_the_harness_alone() {
        let world = World::new(
            pools(CLAUDE_POOLS),
            Vec::new(),
            vec![
                on_entry("t1", "implement", "claude", "sonnet", "working"),
                on_entry("t2", "implement", "claude", "opus", "idle"),
            ],
        );

        assert_eq!(world.grant("t2"), Ok(()));
    }

    #[test]
    fn a_cooling_preferred_harness_falls_back_to_the_next_entry_in_the_pool() {
        let mut world = World::new(pools(CLAUDE_POOLS), Vec::new(), Vec::new()).with_ready_issue(8);
        world.ledger.cooling_harnesses.insert("claude".to_owned());

        let forecast = world.forecast();

        let launched: Vec<String> = forecast.dispatched.iter().map(|plan| plan.entry.label()).collect();
        assert_eq!(launched, ["pi/qwen"]);
    }

    #[test]
    fn a_cooling_preferred_model_falls_back_to_the_next_entry_in_the_pool() {
        let mut world = World::new(pools(CLAUDE_POOLS), Vec::new(), Vec::new()).with_ready_issue(8);
        world.ledger.cooling_models.insert(("claude".to_owned(), "sonnet".to_owned()));

        let forecast = world.forecast();

        let launched: Vec<String> = forecast.dispatched.iter().map(|plan| plan.entry.label()).collect();
        assert_eq!(launched, ["pi/qwen"]);
    }

    #[test]
    fn a_wait_names_every_skipped_entry_and_why_in_pool_order() {
        let mut world =
            World::new(pools(CLAUDE_POOLS), Vec::new(), vec![on_entry("t1", "implement", "pi", "qwen", "working")])
                .with_ready_issue(8);
        world.ledger.cooling_models.insert(("claude".to_owned(), "sonnet".to_owned()));

        let reason = only_wait(&world.forecast()).to_string();

        assert_eq!(
            reason,
            "no free implementation slot: claude/sonnet (claude/sonnet is cooling down after a rate limit); \
             pi/qwen (no free pi slot (1 of 1 held))"
        );
    }

    #[test]
    fn role_slots_list_each_entry_with_its_holders_and_the_live_aeon() {
        let mut aeon = on_harness("t-aeon", None, "working");
        aeon.labels = BTreeMap::from([
            (AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned()),
            (MODEL_LABEL.to_owned(), "fable".to_owned()),
        ]);
        let mut world = World::new(
            config(2),
            Vec::new(),
            vec![
                on_entry("t1", "spec", "claude", "", "working"),
                on_entry("t2", "implement", "claude", "", "idle"),
                aeon,
            ],
        );
        world.ledger.cooling_harnesses.insert("claude".to_owned());

        let slots = role_slots(&world.view());

        let entry = |role, holders: &[&str]| RoleSlots::Entry {
            role,
            entry: "claude".to_owned(),
            limit: 2,
            holders: holders.iter().map(|holder| (*holder).to_owned()).collect(),
            cooling: true,
            implicit: true,
        };
        assert_eq!(
            slots,
            [
                entry(Role::Spec, &["t1"]),
                entry(Role::Implementation, &[]),
                RoleSlots::Aeon { terminal: "t-aeon".to_owned(), model: Some("fable".to_owned()) },
            ]
        );
    }

    #[test]
    fn a_role_full_entry_reads_as_its_role_entry_and_count() {
        let full = role_full(Role::Implementation, "claude/sonnet", 2, 2);
        let cooling = HoldReason::ModelCooling { harness: "claude".to_owned(), model: "fable".to_owned() };

        assert_eq!(full.to_string(), "no free implementation slot on claude/sonnet (2 of 2 held)");
        assert_eq!(skipped("claude/sonnet", full).to_string(), "claude/sonnet (2 of 2 held)");
        assert_eq!(cooling.to_string(), "claude/fable is cooling down after a rate limit");
    }
}
