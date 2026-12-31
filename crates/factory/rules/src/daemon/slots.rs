//! Harness and role pool slots: which daemon agents hold one, which wait on something outside their control, and the
//! grant a message needs before it wakes an idle agent.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use egregore_contracts::issue_control::SlotGate;

use crate::aeon::is_aeon_terminal;
use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::roles::{PoolEntry, Role};
use crate::daemon::stall::{StallFollowUp, StalledWork, follow_up};
use crate::daemon::work_state::Condition;
use crate::daemon::world::MODEL_LABEL;
use crate::daemon::world::{HARNESS_LABEL, REPO_LABEL, WorldView};
use crate::daemon::{ActiveHarnessState, DaemonConfig, full_project_limit, harness_hold};
use crate::fingerprint::Fingerprint;
use crate::ports::{ArchonWorktree, Checkout, RepoId, StalledRun, TerminalInfo};

/// Harness slots, role pool entry slots, and per-project runs held now, updated as a reconciler grants slots and plans
/// launches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slots {
    pub(crate) harnesses: Vec<ActiveHarnessState>,
    entries: Vec<EntryUse>,
    pub(crate) repo_counts: BTreeMap<RepoId, usize>,
    /// Whether agents are at their shared memory limit, so that no slot is given whatever is free.
    at_memory_limit: bool,
    /// Harnesses on which a new agent did not start in time in this pass, so that no launch gets a slot there.
    harnesses_not_starting: BTreeSet<String>,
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
    /// When the entry's model stops cooling down (Unix epoch seconds), while it cools.
    model_cooling_until: Option<u64>,
}

/// The slot a message to a resting daemon agent takes.
struct MessageSlot {
    harness: String,
    entry: Option<usize>,
    repo: Option<RepoId>,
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
                cooldown_until: world.harness_cooling_until(&pool.name),
            })
            .collect();
        let entries = Role::SLOT_HOLDING
            .into_iter()
            .flat_map(|role| world.config.role_pool(&role))
            .map(|entry| EntryUse {
                slots: SlotCount::held(entry_holders(world, &entry).count()),
                model_cooling_until: world.model_cooling_until(&entry.harness, &entry.model),
                entry,
            })
            .collect();
        Self {
            harnesses,
            entries,
            repo_counts: world.active_runs_by_repo(),
            at_memory_limit: world.agents_at_memory_limit(),
            harnesses_not_starting: world.overlay.harnesses_not_starting.clone(),
        }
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
    /// Returns why the message has to wait. Nothing is taken then.
    fn grant(&mut self, world: &WorldView<'_>, terminal: &TerminalInfo) -> Result<(), HoldReason> {
        if let Some(slot) = self.message_slot(world, terminal)? {
            self.hold(SlotClaim::Held, &slot.harness, slot.entry, slot.repo.as_ref());
        }
        Ok(())
    }

    /// Returns why a message to the resting agent in `terminal` waits, taking nothing.
    fn message_hold(&self, world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<HoldReason> {
        self.message_slot(world, terminal).err()
    }

    fn message_slot(&self, world: &WorldView<'_>, terminal: &TerminalInfo) -> Result<Option<MessageSlot>, HoldReason> {
        let Some(pool) = terminal.labels.get(HARNESS_LABEL).and_then(|h| world.config.harness(h)) else {
            return Ok(None);
        };
        if self.at_memory_limit {
            return Err(HoldReason::AtMemoryLimit);
        }
        let repo = terminal.labels.get(REPO_LABEL).and_then(|slug| RepoId::parse(slug).ok());
        if let Some(limit) = repo.as_ref().and_then(|repo| full_project_limit(world.config, &self.repo_counts, repo)) {
            return Err(HoldReason::ProjectFull { limit });
        }
        let hour = world.snapshot.current_hour;
        let entry = self.entries.iter().position(|used| used.entry.runs(terminal));
        let harness = harness_hold(world.config, &self.harnesses, pool, hour);
        let entry_hold = entry.and_then(|index| self.entries[index].hold(world.config, hour));
        if let Some(reason) = later_hold(harness, entry_hold) {
            return Err(reason);
        }
        Ok(Some(MessageSlot { harness: pool.name.clone(), entry, repo }))
    }

    /// Decides how work carrying `fingerprint` on `branch` reaches its agent: a delivery to a ready agent, or a launch
    /// in the checkout of `branch` carrying the fingerprint on a free `implementation` entry when no agent is alive.
    /// `missing` says what happens while `branch` is checked out nowhere. Returns `None` while the work has to wait, which
    /// [`Slots::hand_over_state`] explains, and takes no slot then.
    pub(crate) fn hand_over<'a>(
        &mut self,
        world: &WorldView<'a>,
        repo: &RepoId,
        fingerprint: &Fingerprint,
        branch: &str,
        missing: MissingCheckout,
    ) -> Option<BranchHandover<'a>> {
        match reach(world, repo, fingerprint, branch).ok()?? {
            Reach::Deliver(terminal) => Some(BranchHandover::Deliver(terminal)),
            Reach::Mail(owned) => Some(BranchHandover::Mail(owned)),
            Reach::Launch(None) if missing == MissingCheckout::Waits => None,
            Reach::Launch(checkout) => {
                let entry = self.take(world, &Role::Implementation, repo, SlotGate::Respected).ok()?;
                Some(BranchHandover::Launch(checkout.map(Path::to_path_buf), entry))
            }
        }
    }

    /// Returns where work carrying `fingerprint` on `branch` stands, taking nothing. It is held by what keeps [`reach`]
    /// from finding an agent, or by no slot for the resting agent or for a new one.
    pub(crate) fn hand_over_state(
        &self,
        world: &WorldView<'_>,
        repo: &RepoId,
        fingerprint: &Fingerprint,
        branch: &str,
    ) -> HandOverState {
        if let ImplementingAgent::Stalled(stalled) = world.fingerprinted_agent(fingerprint)
            && let Some(hold) = self.follow_up_hold(world, stalled)
        {
            return HandOverState::Held(hold);
        }
        let hold = match reach(world, repo, fingerprint, branch) {
            Err(hold) => Some(hold),
            Ok(None) => return HandOverState::Underway,
            Ok(Some(Reach::Mail(_))) => None,
            Ok(Some(Reach::Deliver(terminal))) => self.delivery_hold(world, terminal),
            Ok(Some(Reach::Launch(_))) => self.launch_hold(world, &Role::Implementation, repo),
        };
        hold.map_or(HandOverState::Due, HandOverState::Held)
    }

    /// Returns [`Condition::AgentWithoutSlot`] while a message to the resting agent in `terminal` has to wait.
    pub(crate) fn delivery_hold(&self, world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<Condition> {
        let reason = self.message_hold(world, terminal)?;
        Some(Condition::AgentWithoutSlot { terminal: terminal.address.clone(), reason })
    }

    /// Picks the first entry in `role`'s pool that can take work in `repo` now, and holds its slot.
    ///
    /// # Errors
    ///
    /// Returns why the work waits: agents are at their shared memory limit, the project already runs its
    /// `max_concurrent`, or every entry was skipped. A full project and full pools hold nothing where `gate` skips them.
    pub(crate) fn take(
        &mut self,
        world: &WorldView<'_>,
        role: &Role,
        repo: &RepoId,
        gate: SlotGate,
    ) -> Result<PoolEntry, Condition> {
        let index = self.launch_entry(world, role, repo, gate)?;
        let entry = self.entries[index].entry.clone();
        self.hold(SlotClaim::Held, &entry.harness, Some(index), Some(repo));
        Ok(entry)
    }

    /// Holds a slot on the harness of `entry` for a reviewer in `repo`. Reviewers have no role pool.
    ///
    /// # Errors
    ///
    /// Returns why the reviewer waits, as [`Slots::take`] does. Nothing is taken then.
    pub(crate) fn take_for_reviewer(
        &mut self,
        world: &WorldView<'_>,
        repo: &RepoId,
        entry: &PoolEntry,
    ) -> Result<(), Condition> {
        self.check_reviewer(world, repo, entry)?;
        self.hold(SlotClaim::Held, &entry.harness, None, Some(repo));
        Ok(())
    }

    /// Checks that [`Slots::take_for_reviewer`] would hold a slot, taking nothing.
    ///
    /// # Errors
    ///
    /// Returns why the reviewer waits.
    pub(crate) fn check_reviewer(
        &self,
        world: &WorldView<'_>,
        repo: &RepoId,
        entry: &PoolEntry,
    ) -> Result<(), Condition> {
        self.check_launch(world, repo)?;
        let harness = world
            .config
            .harness(&entry.harness)
            .and_then(|pool| harness_hold(world.config, &self.harnesses, pool, world.snapshot.current_hour));
        let model = world.model_cooling_until(&entry.harness, &entry.model).map(|until| HoldReason::ModelCooling {
            harness: entry.harness.clone(),
            model: entry.model.clone(),
            until,
        });
        later_hold(harness, model).map_or(Ok(()), |reason| {
            let skipped = vec![SkippedEntry { entry: entry.label(), reason }];
            Err(Condition::NoFreeSlot { role: Role::Reviewer, skipped })
        })
    }

    /// Holds a slot for the session of `stalled` on its own harness, on the entry that runs its model where the pool still
    /// has one. A session never moves to another harness.
    ///
    /// # Errors
    ///
    /// Returns why the session waits, as [`Slots::take`] does, naming only the entries of its harness.
    pub(crate) fn take_for_session(
        &mut self,
        world: &WorldView<'_>,
        stalled: &StalledRun,
    ) -> Result<PoolEntry, Condition> {
        let index = self.session_entry(world, stalled)?;
        let entry = self.entries[index].entry.clone();
        self.hold(SlotClaim::Held, &entry.harness, Some(index), Some(&stalled.run.repo));
        Ok(entry)
    }

    fn session_entry(&self, world: &WorldView<'_>, stalled: &StalledRun) -> Result<usize, Condition> {
        let run = &stalled.run;
        let role = Role::of_stage(run.stage);
        self.check_launch(world, &run.repo)?;
        let on_harness = |entry: &PoolEntry| entry.harness == run.harness;
        let on_model = |entry: &PoolEntry| on_harness(entry) && run.model.as_ref() == Some(&entry.model);
        let has_model = self.entries.iter().any(|used| used.entry.role == role && on_model(&used.entry));
        self.pick_among(world.config, &role, world.snapshot.current_hour, |entry| {
            if has_model { on_model(entry) } else { on_harness(entry) }
        })
    }

    /// Returns why the follow-up of `stalled` waits for a slot or its checkout, taking nothing.
    pub(crate) fn follow_up_hold<'a>(&self, world: &WorldView<'a>, stalled: &'a StalledRun) -> Option<Condition> {
        match follow_up(world, stalled)? {
            StallFollowUp::Resume(..) => self.session_entry(world, stalled).err(),
            StallFollowUp::Replace(work, _) => {
                let checkout = replacement_checkout(world, stalled, work).err();
                checkout.or_else(|| self.launch_hold(world, &Role::of_stage(stalled.run.stage), &stalled.run.repo))
            }
            StallFollowUp::End
            | StallFollowUp::WaitForOperator
            | StallFollowUp::Ask(_)
            | StallFollowUp::SendBack(..) => None,
        }
    }

    /// Returns why [`Slots::take`] would refuse work in `repo` for `role`, taking nothing.
    pub(crate) fn launch_hold(&self, world: &WorldView<'_>, role: &Role, repo: &RepoId) -> Option<Condition> {
        self.launch_entry(world, role, repo, SlotGate::Respected).err()
    }

    fn launch_entry(
        &self,
        world: &WorldView<'_>,
        role: &Role,
        repo: &RepoId,
        gate: SlotGate,
    ) -> Result<usize, Condition> {
        match gate {
            SlotGate::Respected => self.check_launch(world, repo)?,
            SlotGate::Skipped => self.check_memory_limit()?,
        }
        self.pick_index(world.config, role, world.snapshot.current_hour, gate)
    }

    /// Returns why no agent may start in `repo`, whatever slots are free.
    fn check_launch(&self, world: &WorldView<'_>, repo: &RepoId) -> Result<(), Condition> {
        self.check_memory_limit()?;
        full_project_limit(world.config, &self.repo_counts, repo)
            .map_or(Ok(()), |limit| Err(Condition::ProjectFull { limit }))
    }

    /// Returns the first entry in `role`'s pool that can take work at `hour`, holding nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Condition::AtMemoryLimit`] while agents are at their shared memory limit, and otherwise
    /// [`Condition::NoFreeSlot`] naming every entry, in pool order, and why it was skipped.
    pub(crate) fn pick(
        &self,
        config: &DaemonConfig,
        role: &Role,
        hour: u8,
        gate: SlotGate,
    ) -> Result<PoolEntry, Condition> {
        self.check_memory_limit()?;
        self.pick_index(config, role, hour, gate).map(|index| self.entries[index].entry.clone())
    }

    const fn check_memory_limit(&self) -> Result<(), Condition> {
        if self.at_memory_limit { Err(Condition::AtMemoryLimit) } else { Ok(()) }
    }

    /// Sets aside a slot on `entry`, its harness, and a run in `repo` for an issue the dispatch forecast plans to launch.
    pub(crate) fn occupy(&mut self, entry: &PoolEntry, repo: &RepoId) {
        let index = self.entries.iter().position(|used| &used.entry == entry);
        self.hold(SlotClaim::Planned, &entry.harness, index, Some(repo));
    }

    /// Returns the first entry with a free slot, or else, where `gate` skips full pools, the first that is only full.
    fn pick_index(&self, config: &DaemonConfig, role: &Role, hour: u8, gate: SlotGate) -> Result<usize, Condition> {
        let free = self.pick_among(config, role, hour, |_| true);
        match gate {
            SlotGate::Respected => free,
            SlotGate::Skipped => free.or_else(|hold| self.full_entry(config, role, hour).ok_or(hold)),
        }
    }

    /// Returns the first entry in `role`'s pool that nothing but a full pool holds.
    fn full_entry(&self, config: &DaemonConfig, role: &Role, hour: u8) -> Option<usize> {
        self.entries.iter().position(|used| {
            let holds = [self.pool_hold(config, used, hour), used.hold(config, hour)];
            used.entry.role == *role && holds.iter().flatten().all(HoldReason::is_full_pool)
        })
    }

    fn pick_among(
        &self,
        config: &DaemonConfig,
        role: &Role,
        hour: u8,
        takes: impl Fn(&PoolEntry) -> bool,
    ) -> Result<usize, Condition> {
        let mut skipped = Vec::new();
        let of_role = |(_, used): &(usize, &EntryUse)| used.entry.role == *role && takes(&used.entry);
        for (index, used) in self.entries.iter().enumerate().filter(of_role) {
            match self.entry_hold(config, used, hour) {
                None => return Ok(index),
                Some(reason) => skipped.push(SkippedEntry { entry: used.entry.label(), reason }),
            }
        }
        Err(Condition::NoFreeSlot { role: role.clone(), skipped })
    }

    fn entry_hold(&self, config: &DaemonConfig, used: &EntryUse, hour: u8) -> Option<HoldReason> {
        later_hold(self.pool_hold(config, used, hour), used.hold(config, hour))
    }

    /// Returns why the harness of `used` takes no more launches at `hour`.
    fn pool_hold(&self, config: &DaemonConfig, used: &EntryUse, hour: u8) -> Option<HoldReason> {
        let harness = &used.entry.harness;
        if self.harnesses_not_starting.contains(harness) {
            return Some(HoldReason::HarnessNotStarting { harness: harness.clone() });
        }
        harness_hold(config, &self.harnesses, config.harness(harness)?, hour)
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

/// Returns the harness's hold before the entry's, except that of two cooldowns the one that ends later holds the work.
fn later_hold(harness: Option<HoldReason>, entry: Option<HoldReason>) -> Option<HoldReason> {
    match (harness, entry) {
        (
            Some(HoldReason::HarnessCooling { until: harness_until, .. }),
            Some(model @ HoldReason::ModelCooling { until, .. }),
        ) if until > harness_until => Some(model),
        (harness, entry) => harness.or(entry),
    }
}

impl EntryUse {
    /// Returns why this entry takes no more work at `hour`: its model cools down, or its slots are all held or planned.
    fn hold(&self, config: &DaemonConfig, hour: u8) -> Option<HoldReason> {
        let entry = &self.entry;
        let limit = entry.slot_limit(config.schedule, hour);
        if let Some(until) = self.model_cooling_until {
            Some(HoldReason::ModelCooling { harness: entry.harness.clone(), model: entry.model.clone(), until })
        } else {
            self.slots.full(limit).map(|slots| HoldReason::RoleFull {
                role: entry.role.clone(),
                entry: entry.label(),
                slots,
            })
        }
    }
}

/// The agent work on a branch can reach now.
pub(crate) enum Reach<'a> {
    /// The ready agent in this terminal.
    Deliver(&'a TerminalInfo),
    /// The archon that owns the branch.
    Mail(&'a ArchonWorktree),
    /// A new agent, in the checkout of the branch carrying the fingerprint, or `None` while it is checked out nowhere.
    Launch(Option<&'a Path>),
}

/// Returns the agent that work carrying `fingerprint` on `branch` can reach, slots aside. Returns `None` while an agent
/// works on it.
///
/// # Errors
///
/// Returns why no agent can take it: one stopped on an error, the operator decides about a stalled one, the branch is
/// checked out without the fingerprint, or the archon that owns it may no longer change `repo`.
pub(crate) fn reach<'a>(
    world: &WorldView<'a>,
    repo: &RepoId,
    fingerprint: &Fingerprint,
    branch: &str,
) -> Result<Option<Reach<'a>>, Condition> {
    Ok(match world.fingerprinted_agent(fingerprint) {
        ImplementingAgent::Ready(terminal) => Some(Reach::Deliver(terminal)),
        ImplementingAgent::Absent => {
            let checkout = world.launch_checkout(repo, fingerprint, branch)?;
            Some(Reach::Launch(checkout.map(|checkout| checkout.path.as_path())))
        }
        ImplementingAgent::Errored(terminal) => return Err(Condition::agent_errored(world, terminal)),
        ImplementingAgent::Archon(owned) => Some(Reach::Mail(owned)),
        ImplementingAgent::BarredArchon(owned) => return Err(Condition::barred_archon(owned)),
        ImplementingAgent::Stalled(stalled) => match world.stall_with_operator(stalled) {
            Some(hold) => return Err(hold),
            None => None,
        },
        ImplementingAgent::Busy => None,
    })
}

/// Returns the checkout in which a new agent takes over the work of `stalled`. An issue's agent opens or reuses the
/// issue's own worktree instead, and gets none here.
///
/// # Errors
///
/// Returns why no agent may start, as [`WorldView::launch_checkout`] does.
pub(crate) fn replacement_checkout<'a>(
    world: &WorldView<'a>,
    stalled: &StalledRun,
    work: StalledWork<'_>,
) -> Result<Option<&'a Checkout>, Condition> {
    match (work, &stalled.run.fingerprint) {
        (StalledWork::PullRequest(pr), Some(fingerprint)) => {
            world.launch_checkout(&stalled.run.repo, fingerprint, &pr.head_ref)
        }
        (StalledWork::PullRequest(_) | StalledWork::Issue(_), _) => Ok(None),
    }
}

/// Where work for the agent on a branch stands.
pub(crate) enum HandOverState {
    /// An agent already works on it.
    Underway,
    /// It can be delivered, or an agent launched for it, now.
    Due,
    Held(Condition),
}

/// How work on a branch reaches its implementing agent.
pub(crate) enum BranchHandover<'a> {
    /// Deliver the work to the ready agent in this terminal through [`Slots::deliver`].
    Deliver(&'a TerminalInfo),
    /// Queue the work in the mailbox of the archon that owns the branch.
    Mail(&'a ArchonWorktree),
    /// Launch an agent on this `implementation` entry, in this checkout or, with none, in a worktree the launch opens.
    Launch(Option<PathBuf>, PoolEntry),
}

/// What work for an agent does while its branch is checked out nowhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MissingCheckout {
    Waits,
    /// The launch opens a worktree for the branch.
    Opens,
}

/// Why a message to an idle agent, or a launch on one role pool entry, waits for a later pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldReason {
    HarnessFull {
        harness: String,
        slots: SlotUse,
    },
    /// `until` is when the cooldown ends (Unix epoch seconds).
    HarnessCooling {
        harness: String,
        until: u64,
    },
    /// A new agent on the harness did not start in time in this pass.
    HarnessNotStarting {
        harness: String,
    },
    RoleFull {
        role: Role,
        entry: String,
        slots: SlotUse,
    },
    /// `until` is when the cooldown ends (Unix epoch seconds).
    ModelCooling {
        harness: String,
        model: String,
        until: u64,
    },
    ProjectFull {
        limit: usize,
    },
    AtMemoryLimit,
}

impl HoldReason {
    /// Returns when the hold ends (Unix epoch seconds): a cooldown's end, or `None` for every other hold.
    #[must_use]
    pub const fn until(&self) -> Option<u64> {
        match self {
            Self::HarnessCooling { until, .. } | Self::ModelCooling { until, .. } => Some(*until),
            Self::HarnessFull { .. }
            | Self::HarnessNotStarting { .. }
            | Self::RoleFull { .. }
            | Self::ProjectFull { .. }
            | Self::AtMemoryLimit => None,
        }
    }

    /// Returns whether agents hold every slot, and nothing else holds the work. A pool with a limit of zero is turned off
    /// and not full.
    pub(crate) const fn is_full_pool(&self) -> bool {
        match self {
            Self::HarnessFull { slots, .. } | Self::RoleFull { slots, .. } => slots.limit > 0,
            Self::HarnessCooling { .. }
            | Self::HarnessNotStarting { .. }
            | Self::ModelCooling { .. }
            | Self::ProjectFull { .. }
            | Self::AtMemoryLimit => false,
        }
    }
}

impl fmt::Display for HoldReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HarnessFull { harness, slots } => write!(f, "no free {harness} slot ({slots})"),
            Self::HarnessCooling { harness, .. } => write!(f, "{harness} is cooling down after a rate limit"),
            Self::HarnessNotStarting { harness } => write!(f, "{harness} did not start an agent in time in this pass"),
            Self::RoleFull { role, entry, slots } => write!(f, "no free {role} slot on {entry} ({slots})"),
            Self::ModelCooling { harness, model, .. } => {
                write!(f, "{harness}/{model} is cooling down after a rate limit")
            }
            Self::ProjectFull { limit } => write!(f, "project already runs its max_concurrent of {limit}"),
            Self::AtMemoryLimit => f.write_str("agents are at their shared memory limit"),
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
            | HoldReason::ProjectFull { .. }
            | HoldReason::HarnessNotStarting { .. }
            | HoldReason::AtMemoryLimit) => write!(f, "{} ({reason})", self.entry),
        }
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
        let cooling = world.is_harness_cooling(&entry.harness)
            || world.model_cooling_until(&entry.harness, &entry.model).is_some();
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
    use egregore_contracts::issue_control::SlotGate;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{HarnessSlots, HoldReason, RoleSlots, SkippedEntry, SlotUse, Slots, harness_slots, role_slots};
    use crate::aeon::{AEON_ROLE_LABEL, AEON_ROLE_VALUE};
    use crate::config::TrackerKind;
    use crate::daemon::effect::{Effect, MessagePurpose};
    use crate::daemon::reconciler::forecast_dispatch;
    use crate::daemon::roles::Role;
    use crate::daemon::stall::LabelledAgent;
    use crate::daemon::work_state::{Condition, WaitsOn};
    use crate::daemon::world::testing::{empty_project, queued_issue};
    use crate::daemon::world::{
        HARNESS_LABEL, ISSUE_LABEL, LedgerSnapshot, MODEL_LABEL, Observed, PassOverlay, ProjectWorld, REPO_LABEL,
        STAGE_LABEL, WorldDiff, WorldSnapshot, WorldView,
    };
    use crate::daemon::{DaemonConfig, DispatchForecast, QueuedIssue, WaitingIssue};
    use crate::labels::Priority;
    use crate::ports::{Checkout, IssueId, OpenPullRequest, RepoId, TerminalActivity, TerminalInfo};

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
                open_prs: Observed::Fresh(open_prs),
                checkouts: Observed::Fresh(vec![Checkout {
                    path: PathBuf::from(WORKTREE),
                    branch: BRANCH.to_owned(),
                    head: "h".to_owned(),
                    fingerprint: None,
                }]),
                ..empty_project(green())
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
        world.ledger.cooling_harnesses.insert("claude".to_owned(), 5_000);
        let mut slots = Slots::from_world(&world.view());

        let held = slots.grant(&world.view(), world.terminal("t1"));

        assert_eq!(held, Err(HoldReason::HarnessCooling { harness: "claude".to_owned(), until: 5_000 }));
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
    fn at_the_memory_limit_a_resting_agents_message_waits_whatever_else_holds_it() {
        // Setup
        let at_limit = |mut world: World| {
            world.ledger.memory_limit_since = Some(900);
            world
        };
        let resting = || vec![agent("t1", "implement", "working"), agent("t2", "implement", "idle")];
        let free = at_limit(World::new(config(3), Vec::new(), resting()));
        let mut cooling = at_limit(World::new(config(3), Vec::new(), resting()));
        cooling.ledger.cooling_harnesses.insert("claude".to_owned(), 5_000);
        let mut one_run = config(3);
        one_run.projects = DaemonConfig::parse("[projects.\"acme/green\"]\npath = \"/repo\"\nmax_concurrent = 1\n")
            .expect("projects")
            .projects;
        let full_project = at_limit(World::new(one_run, Vec::new(), resting()));

        // Execute
        let held = [free, cooling, full_project].map(|world| {
            let view = world.view();
            let launch = Slots::from_world(&view).take(&view, &Role::Implementation, &green(), SlotGate::Respected);
            (world.grant("t2"), launch.map(drop))
        });

        // Assert
        let expected = (Err(HoldReason::AtMemoryLimit), Err(Condition::AtMemoryLimit));
        assert_eq!(held, [expected.clone(), expected.clone(), expected]);
    }

    #[test]
    fn at_the_memory_limit_messages_that_take_no_slot_still_go_out() {
        // Setup
        let mut working = agent("t1", "implement", "working");
        working.labels.insert(ISSUE_LABEL.to_owned(), "#5".to_owned());
        let purpose = MessagePurpose::Continue(Box::new(LabelledAgent::read(&working).expect("labels")));
        let mut world = World::new(config(1), Vec::new(), vec![on_harness("t-shell", None, "idle"), working]);
        world.ledger.memory_limit_since = Some(900);
        let mut slots = Slots::from_world(&world.view());

        // Execute
        let outside = slots.grant(&world.view(), world.terminal("t-shell"));
        let delivered = slots.deliver(&world.view(), world.terminal("t1"), purpose);

        // Assert
        assert_eq!(outside, Ok(()));
        assert!(matches!(delivered.effect, Effect::MessageAgent { .. }), "{delivered:?}");
    }

    #[test]
    fn a_ready_issue_waits_for_memory_with_free_slots_once_the_pass_has_seen_the_limit() {
        // Setup
        let mut world = World::new(pools(CLAUDE_POOLS), Vec::new(), Vec::new()).with_ready_issue(8);
        world.overlay.hold_at_memory_limit(Some(900));
        world.overlay.hold_at_memory_limit(None);

        // Execute
        let forecast = world.forecast();

        // Assert
        let waits = only_wait(&forecast);
        assert_eq!(waits, &Condition::AtMemoryLimit);
        assert_eq!((waits.name(), waits.until(), waits.is_recorded()), ("at_memory_limit", None, true));
        assert_eq!(waits.waits_on(), WaitsOn::Egregore);
        assert_eq!(waits.to_string(), "agents are at their shared memory limit");
    }

    #[test]
    fn hold_reasons_read_as_why_the_message_waits() {
        // Setup
        let full =
            HoldReason::HarnessFull { harness: "claude".to_owned(), slots: SlotUse { held: 2, planned: 0, limit: 2 } };
        let cooling = HoldReason::HarnessCooling { harness: "claude".to_owned(), until: 5_000 };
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
                conditions: vec![Condition::NoFreeSlot { role: Role::Implementation, skipped }],
            }]
        });
        assert_eq!(waits, expected);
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
        world.ledger.cooling_harnesses.insert("claude".to_owned(), 5_000);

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
            priority: Priority::Position(2),
            ..queued_issue(green(), IssueId::GitHub(number), TrackerKind::GitHub.pickup_stage())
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

    fn only_wait(forecast: &DispatchForecast) -> &Condition {
        assert!(forecast.dispatched.is_empty(), "{forecast:?}");
        let [waiting] = forecast.waiting.as_slice() else {
            panic!("expected one waiting issue, got {forecast:?}");
        };
        let [condition] = waiting.conditions.as_slice() else {
            panic!("expected one condition, got {waiting:?}");
        };
        condition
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
        world.ledger.cooling_harnesses.insert("pi".to_owned(), 5_000);

        let forecast = world.forecast();

        assert_eq!(
            only_wait(&forecast),
            &Condition::NoFreeSlot {
                role: Role::Implementation,
                skipped: vec![
                    skipped("claude/sonnet", role_full(Role::Implementation, "claude/sonnet", 1, 1)),
                    skipped("pi/qwen", HoldReason::HarnessCooling { harness: "pi".to_owned(), until: 5_000 }),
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
            &Condition::NoFreeSlot { role: Role::Implementation, skipped: vec![skipped("pi/qwen", pi_full())] }
        );
        assert_eq!(
            only_wait(&spec.forecast()),
            &Condition::NoFreeSlot { role: Role::Spec, skipped: vec![skipped("pi/qwen", pi_full())] }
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
        world.ledger.cooling_models.insert(("claude".to_owned(), "sonnet".to_owned()), 5_000);

        let held = world.grant("t1");

        assert_eq!(
            held,
            Err(HoldReason::ModelCooling { harness: "claude".to_owned(), model: "sonnet".to_owned(), until: 5_000 })
        );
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
        world.ledger.cooling_harnesses.insert("claude".to_owned(), 5_000);

        let forecast = world.forecast();

        let launched: Vec<String> = forecast.dispatched.iter().map(|plan| plan.entry.label()).collect();
        assert_eq!(launched, ["pi/qwen"]);
    }

    #[test]
    fn a_cooling_preferred_model_falls_back_to_the_next_entry_in_the_pool() {
        let mut world = World::new(pools(CLAUDE_POOLS), Vec::new(), Vec::new()).with_ready_issue(8);
        world.ledger.cooling_models.insert(("claude".to_owned(), "sonnet".to_owned()), 5_000);

        let forecast = world.forecast();

        let launched: Vec<String> = forecast.dispatched.iter().map(|plan| plan.entry.label()).collect();
        assert_eq!(launched, ["pi/qwen"]);
    }

    #[test]
    fn a_launch_that_skips_slots_takes_a_full_harness_and_never_one_that_is_turned_off() {
        // Setup
        let off_then_full = "[harnesses.claude]\ndaytime_slots = 0\nnighttime_slots = 0\n\
                             [harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"qwen\"\n";
        let working = on_entry("t1", "implement", "pi", "qwen", "working");
        let world = World::new(pools(off_then_full), Vec::new(), vec![working]);
        let slots = Slots::from_world(&world.view());
        let pick = |gate| slots.pick(&world.config, &Role::Implementation, 14, gate).ok().map(|entry| entry.harness);

        // Execute
        let picked = [SlotGate::Respected, SlotGate::Skipped].map(pick);

        // Assert
        assert_eq!(picked, [None, Some("pi".to_owned())]);
    }

    #[test]
    fn a_wait_names_every_skipped_entry_and_why_in_pool_order() {
        let mut world =
            World::new(pools(CLAUDE_POOLS), Vec::new(), vec![on_entry("t1", "implement", "pi", "qwen", "working")])
                .with_ready_issue(8);
        world.ledger.cooling_models.insert(("claude".to_owned(), "sonnet".to_owned()), 5_000);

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
        world.ledger.cooling_harnesses.insert("claude".to_owned(), 5_000);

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
        let cooling =
            HoldReason::ModelCooling { harness: "claude".to_owned(), model: "fable".to_owned(), until: 5_000 };

        assert_eq!(full.to_string(), "no free implementation slot on claude/sonnet (2 of 2 held)");
        assert_eq!(skipped("claude/sonnet", full).to_string(), "claude/sonnet (2 of 2 held)");
        assert_eq!(cooling.to_string(), "claude/fable is cooling down after a rate limit");
    }
}
