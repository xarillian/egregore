//! The `IssueControl` capability: what the operator does to single issues, so that each can be undone. A start and a
//! resume apply when the undo time ends. Every other action applies at once.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use capnp::capability::Rc;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::issue_control::{
    IssueActionKind, IssueChangeState, IssueOutsideQueue, IssueTriageGate, RecentIssueChange, SlotGate,
};
use egregore_contracts::time::{as_ms, now_ms, undo_over_at_secs};
use egregore_contracts::wire::issue_control::{write_issue_change, write_issue_outside_queue};
use egregore_contracts::wire::{list_len, write_list};
use egregore_contracts::{HarnessLauncher, StopRequest};
use egregore_factory_ledger::{SqliteLedger, StateReader};
use egregore_factory_rules::daemon_log::DaemonLog;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::issue_control::{AgentPresence, IssueStanding};
use egregore_factory_rules::ports::{
    ChosenIssue, ChosenIssues, IssueAction, IssueChange, IssueChoiceStore as _, IssueId, IssueState, RepoId,
    StartChoice, UndoTime,
};
use egregore_factory_workflows::stop::{IssueAgents, pause_issue, resume_issue};
use egregore_factory_workflows::work_registry::{LocatedIssue, Reading, WorkRegistry, work_id};
use egregore_swarm_server::SwarmHandle;

use crate::off_thread::{off_thread, read_state};
use crate::wiring::now_epoch_secs;
use crate::work_viewer::not_read;

/// How many issues one `outsideQueue` call returns at most.
const OUTSIDE_LIMIT: usize = 40;

/// Reads the state of issues from the tracker of a project.
pub(crate) type IssueStates =
    Arc<dyn Fn(&RepoId, &BTreeSet<IssueId>) -> Result<BTreeMap<IssueId, IssueState>> + Send + Sync>;

/// What `IssueControl` works with.
#[derive(Clone)]
pub(crate) struct IssueControlSources {
    pub(crate) registry: WorkRegistry,
    pub(crate) swarm: SwarmHandle,
    pub(crate) db_path: PathBuf,
    pub(crate) issue_states: IssueStates,
    pub(crate) agents: PausedAgents,
}

/// Stops and continues the agents of the issues that the operator pauses and resumes.
#[derive(Clone)]
pub(crate) struct PausedAgents {
    pub(crate) registry: WorkRegistry,
    pub(crate) db_path: PathBuf,
    pub(crate) launcher: Arc<dyn HarnessLauncher + Send + Sync>,
    pub(crate) log: Arc<dyn DaemonLog + Send + Sync>,
    /// Held while the agents of an issue get their messages, so that those of a pause and of its undo never mix.
    pub(crate) messaging: Arc<Mutex<()>>,
}

impl PausedAgents {
    /// Asks the working agents of `issue` to stop while the operator pauses it, and else tells those asked at or after
    /// `asked_since` (Unix epoch seconds) to continue.
    fn follow_choice(&self, repo: RepoId, issue: IssueId, asked_since: u64) -> Result<()> {
        let messaging = self.messaging.lock().unwrap_or_else(PoisonError::into_inner);
        let ledger = SqliteLedger::open(&self.db_path)?;
        let key = (repo, issue);
        let is_paused = ledger.chosen_issues()?.get(&key).is_some_and(ChosenIssue::is_paused);
        let agents = self.agents_of(key);
        let followed = if is_paused {
            pause_issue(&*self.launcher, &ledger, &*self.log, &agents, now_epoch_secs())
        } else {
            resume_issue(&*self.launcher, &ledger, &*self.log, &agents, asked_since, now_epoch_secs())
        };
        drop(messaging);
        followed
    }

    /// Returns whether the operator paused the issue of the agent that `request` is for.
    pub(crate) fn include(&self, request: &StopRequest) -> Result<bool> {
        let chosen = SqliteLedger::open(&self.db_path)?.chosen_issues()?;
        let paused: Vec<_> = chosen.into_iter().filter(|(_, chosen)| chosen.is_paused()).collect();
        if paused.is_empty() {
            return Ok(false);
        }
        let terminals = self.launcher.list_terminals()?;
        let terminal = terminals.iter().find(|terminal| request.is_for(terminal));
        Ok(terminal
            .is_some_and(|terminal| paused.into_iter().any(|(issue, _)| self.agents_of(issue).work_in(terminal))))
    }

    fn agents_of(&self, (repo, issue): (RepoId, IssueId)) -> IssueAgents {
        IssueAgents::on(repo, issue, Some(&self.registry))
    }
}

/// Whether actions are taken now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taking {
    Starting,
    Open,
    Stopping,
}

/// Takes the operator's actions on issues. Runs on a `LocalSet`, whose tasks end the undo times.
#[derive(Clone)]
pub(crate) struct IssueControl {
    sources: Rc<IssueControlSources>,
    taking: Rc<Cell<Taking>>,
}

impl IssueControl {
    /// Returns a control that refuses every action until [`IssueControl::open`].
    pub(crate) fn new(sources: IssueControlSources) -> Self {
        Self { sources: Rc::new(sources), taking: Rc::new(Cell::new(Taking::Starting)) }
    }

    pub(crate) fn client(&self) -> fc::issue_control::Client {
        capnp_rpc::new_client(IssueControlServer { control: self.clone() })
    }

    /// Marks what an earlier daemon left waiting as not applied, then takes new actions. Call it only once no other daemon
    /// runs.
    pub(crate) async fn open(&self) {
        let marked = self.with_ledger(|ledger| ledger.mark_issue_changes_not_applied()).await;
        self.report("read the changes of issues", marked);
        self.taking.set(Taking::Open);
    }

    /// Takes no more actions, then applies every change that waits.
    pub(crate) async fn finish(&self) {
        // Set this before the first await, so that no action comes after the changes are listed.
        self.taking.set(Taking::Stopping);
        let chosen = self.with_ledger(|ledger| ledger.chosen_issues()).await;
        let Some(chosen) = self.report("read the changes of issues", chosen) else { return };
        for change in chosen.into_values().filter_map(|chosen| chosen.change) {
            if change.state == IssueChangeState::Waiting {
                self.report("change an issue", self.settle(change.id).await);
            }
        }
    }

    /// Takes `action` on the issue with `id` and returns the change.
    async fn act(&self, id: String, action: IssueAction) -> Result<u64> {
        self.check_open()?;
        let (sources, undo_ms) = (Rc::clone(&self.sources), self.undo_ms());
        let located = sources.registry.locate(&id).ok_or_else(not_read)?;
        let located = located.ok_or_else(|| Error::Validation(format!("No project of the daemon has `{id}`.")))?;
        let work =
            IssueWork { db_path: sources.db_path.clone(), issue_states: Arc::clone(&sources.issue_states), located };
        let Recorded { change, settled } = off_thread(move || work.record(action, undo_ms)).await?;
        self.follow(&change)?;
        if let Some(settled) = settled {
            self.message_agents_of_settled(settled);
        }
        Ok(change.id)
    }

    async fn bring_back_removed(&self, project: String) -> Result<Vec<u64>> {
        self.check_open()?;
        let (repo, undo) = (RepoId::parse(&project)?, self.undo_time());
        let changes = self.with_ledger(move |ledger| ledger.bring_back_removed(&repo, undo)).await?;
        for change in &changes {
            self.follow(change)?;
        }
        Ok(changes.iter().map(|change| change.id).collect())
    }

    async fn undo(&self, id: u64) -> Result<()> {
        let change = self.with_ledger(move |ledger| ledger.undo_issue_change(id, now_ms())).await?;
        if change.action == IssueAction::Pause {
            self.message_agents_of_pause(change);
        }
        self.sources.swarm.request_look()
    }

    async fn send_again(&self, id: u64) -> Result<()> {
        self.check_open()?;
        let (undo, registry) = (self.undo_time(), self.sources.registry.clone());
        let change = self
            .with_ledger(move |ledger| {
                let chosen = ledger.chosen_issues()?;
                let sent = chosen.values().find(|chosen| chosen.change.as_ref().is_some_and(|change| change.id == id));
                if let Some((chosen, change)) = sent.and_then(|chosen| Some((chosen, chosen.change.as_ref()?))) {
                    let located = registry.locate(&work_id(&change.repo, &change.issue)).flatten();
                    check(located.as_ref(), Some(chosen), change.action.kind())?;
                }
                ledger.send_issue_change_again(id, undo)
            })
            .await?;
        self.follow(&change)
    }

    /// Returns the changes that can still be undone, and those not applied, from the oldest.
    async fn changes(&self) -> Result<Vec<RecentIssueChange>> {
        let (chosen, now_ms) = (self.chosen().await?, now_ms());
        let is_recent = |change: &IssueChange| match change.state {
            IssueChangeState::Waiting | IssueChangeState::NotApplied => true,
            IssueChangeState::Applied => change.undo_until_ms > now_ms,
        };
        let recent = chosen.into_values().filter_map(|chosen| chosen.change).filter(is_recent);
        let mut changes: Vec<_> = recent.map(|change| recent_change(&change)).collect();
        changes.sort_by_key(|change| change.id);
        Ok(changes)
    }

    /// Returns the open issues outside the queue that `query` finds, those that the operator removed first.
    async fn outside_queue(&self, query: &str) -> Result<Vec<IssueOutsideQueue>> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let registry = &self.sources.registry;
        let trackers = registry.trackers().ok_or_else(not_read)?;
        let (chosen, open) =
            read_state(&self.sources.db_path, |state| Ok((state.chosen_issues()?, state.open_issues()?))).await?;
        let polling = self.sources.swarm.state.polling_state()?;
        let reading = Reading { polling, chosen: &chosen, now_epoch_secs: now_epoch_secs() };
        let listed: BTreeSet<String> =
            registry.issues(&reading).ok_or_else(not_read)?.into_iter().map(|issue| issue.id).collect();
        let mut found = Vec::new();
        for issue in open {
            let text = format!("{} {}", issue.issue, issue.title).to_lowercase();
            let Some(tracker) = trackers.get(&issue.repo) else { continue };
            if !words.iter().all(|word| text.contains(word)) {
                continue;
            }
            // The ledger keeps the issues of the tracker that a project had before.
            let Ok(issue_id) = IssueId::parse_for_tracker(&issue.issue, *tracker) else { continue };
            let id = work_id(&issue.repo, &issue_id);
            let chosen = chosen.get(&(issue.repo.clone(), issue_id));
            // The queue lists an issue that was just added from the next pass on.
            if !listed.contains(&id) && !chosen.is_some_and(ChosenIssue::is_in_queue) {
                let is_removed = chosen.is_some_and(ChosenIssue::is_left_out);
                let project = issue.repo.to_string();
                found.push(IssueOutsideQueue { id, project, issue: issue.issue, title: issue.title, is_removed });
            }
        }
        found.sort_by_key(|issue| !issue.is_removed);
        found.truncate(OUTSIDE_LIMIT);
        Ok(found)
    }

    /// Does what a recorded `change` asks for now, and ends its undo time later.
    fn follow(&self, change: &IssueChange) -> Result<()> {
        if change.action == IssueAction::Pause {
            self.message_agents_of_pause(change.clone());
        }
        let (control, id) = (self.clone(), change.id);
        let undo_time = Duration::from_millis(change.undo_ms);
        // A pass compares whole seconds, so it sees the undo time end at the next one.
        let due_ms = undo_over_at_secs(change.undo_until_ms).saturating_mul(1_000);
        drop(tokio::task::spawn_local(async move {
            tokio::time::sleep(undo_time).await;
            // The ledger applies all of a change or none of it, so one that failed can be tried again.
            while control.report("change an issue", control.settle(id).await).is_none() {
                tokio::time::sleep(undo_time.max(RETRY)).await;
            }
            tokio::time::sleep(Duration::from_millis(due_ms.saturating_sub(now_ms()))).await;
            control.report("ask for a pass", control.sources.swarm.request_look());
        }));
        self.sources.swarm.request_look()
    }

    /// Applies the change `id` if it still waits.
    async fn settle(&self, id: u64) -> Result<()> {
        match self.with_ledger(move |ledger| ledger.settle_issue_change(id)).await? {
            // Wait for the messages, so that a daemon that ends sends them first.
            Some(settled) => self.continue_agents(settled).await,
            None => Ok(()),
        }
    }

    /// Messages the agents of a change that a newer one settled before its undo time ended. Does not wait for it, since a
    /// terminal can be slow.
    fn message_agents_of_settled(&self, settled: IssueChange) {
        let control = self.clone();
        drop(tokio::task::spawn_local(async move {
            control.report("message the agents of an issue", control.continue_agents(settled).await);
        }));
    }

    /// Tells the agents of the issue to continue after a resume or a start, unless the operator paused it since.
    async fn continue_agents(&self, settled: IssueChange) -> Result<()> {
        if matches!(settled.action, IssueAction::Resume | IssueAction::Start(_)) {
            self.follow_choice(settled, 0).await?;
        }
        Ok(())
    }

    /// Messages the agents of the issue that `pause` is about, after the pause or its undo. Does not wait for it, since a
    /// terminal can be slow.
    fn message_agents_of_pause(&self, pause: IssueChange) {
        // An undo can land before the pause sends its messages. Neither may continue an agent that was asked to stop
        // before the pause.
        let asked_since = UndoTime::ending_at(pause.undo_until_ms, pause.undo_ms).from_secs();
        let control = self.clone();
        drop(tokio::task::spawn_local(async move {
            control.report("message the agents of an issue", control.follow_choice(pause, asked_since).await);
        }));
    }

    async fn follow_choice(&self, change: IssueChange, asked_since: u64) -> Result<()> {
        let agents = self.sources.agents.clone();
        off_thread(move || agents.follow_choice(change.repo, change.issue, asked_since)).await
    }

    async fn chosen(&self) -> Result<ChosenIssues> {
        read_state(&self.sources.db_path, StateReader::chosen_issues).await
    }

    async fn with_ledger<T: Send + 'static>(
        &self,
        run: impl FnOnce(&SqliteLedger) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db_path = self.sources.db_path.clone();
        off_thread(move || run(&SqliteLedger::open(&db_path)?)).await
    }

    fn undo_time(&self) -> UndoTime {
        UndoTime::starting_now((self.sources.swarm.undo_time)())
    }

    fn undo_ms(&self) -> u64 {
        as_ms((self.sources.swarm.undo_time)())
    }

    fn check_open(&self) -> Result<()> {
        match self.taking.get() {
            Taking::Open => Ok(()),
            Taking::Starting => Err(Error::Validation("The daemon is starting.".to_owned())),
            Taking::Stopping => Err(Error::Validation("The daemon is stopping.".to_owned())),
        }
    }

    /// Returns what `done` holds, or logs its error, which no caller waits for.
    fn report<T>(&self, call: &str, done: Result<T>) -> Option<T> {
        done.inspect_err(|error| (self.sources.swarm.log_failure)(call, error)).ok()
    }
}

/// How long to wait at least before a change that the ledger did not take is tried again.
const RETRY: Duration = Duration::from_secs(1);

/// An action on one issue, for a thread that may block.
struct IssueWork {
    db_path: PathBuf,
    issue_states: IssueStates,
    located: LocatedIssue,
}

/// A recorded change, with the earlier one that it settled, whose agents nobody has messaged.
struct Recorded {
    change: IssueChange,
    settled: Option<IssueChange>,
}

impl IssueWork {
    fn record(&self, action: IssueAction, undo_ms: u64) -> Result<Recorded> {
        let ledger = SqliteLedger::open(&self.db_path)?;
        let LocatedIssue { repo, issue_id, step, .. } = &self.located;
        let chosen = ledger.chosen_issues()?.remove(&(repo.clone(), issue_id.clone()));
        check(Some(&self.located), chosen.as_ref(), action.kind())?;
        if step.is_none() && matches!(action, IssueAction::Start(_) | IssueAction::AddToQueue) {
            self.require_open(repo, issue_id)?;
        }
        let earlier = chosen.and_then(|chosen| chosen.change);
        let settled = match earlier.filter(|earlier| earlier.is_settled_by(action.kind())) {
            Some(earlier) => ledger.settle_issue_change(earlier.id)?,
            None => None,
        };
        // Start the undo time here, since the tracker can answer late.
        let undo = UndoTime { from_ms: now_ms(), length_ms: undo_ms };
        Ok(Recorded { change: ledger.change_issue(repo, issue_id, action, undo)?, settled })
    }

    /// Asks the tracker, since the ledger is only as fresh as the last pass.
    fn require_open(&self, repo: &RepoId, issue: &IssueId) -> Result<()> {
        let states = (self.issue_states)(repo, &BTreeSet::from([issue.clone()]))?;
        if states.get(issue) == Some(&IssueState::Open) {
            return Ok(());
        }
        Err(Error::Validation(format!("{repo} has no open issue {issue}.")))
    }
}

/// Refuses an action that the issue at `located` does not take now.
fn check(located: Option<&LocatedIssue>, chosen: Option<&ChosenIssue>, action: IssueActionKind) -> Result<()> {
    let step = located.and_then(|located| located.step);
    let agent = located.map_or(AgentPresence::Absent, |located| located.agent);
    let refusal = IssueStanding { step, agent, chosen }.refusal(action);
    refusal.map_or(Ok(()), |refusal| Err(Error::Validation(refusal.to_owned())))
}

fn recent_change(change: &IssueChange) -> RecentIssueChange {
    RecentIssueChange {
        id: change.id,
        work: work_id(&change.repo, &change.issue),
        project: change.repo.to_string(),
        issue: change.issue.to_string(),
        action: change.action.kind(),
        undo_until_ms: change.undo_until_ms,
        undo_ms: change.undo_ms,
        state: change.state,
    }
}

struct IssueControlServer {
    control: IssueControl,
}

/// Answers a call that takes only the ID of an issue with the change that `$action` makes.
macro_rules! take {
    ($self:ident, $params:ident, $results:ident, $action:expr) => {{
        let id = $params.get()?.get_id()?.to_string()?;
        $results.get().set_change($self.control.act(id, $action).await?);
        Ok(())
    }};
}

impl fc::issue_control::Server for IssueControlServer {
    async fn start(
        self: Rc<Self>,
        params: fc::issue_control::StartParams,
        mut results: fc::issue_control::StartResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let start = StartChoice {
            triage: if asked.get_skip_triage() { IssueTriageGate::Skipped } else { IssueTriageGate::Respected },
            slots: if asked.get_skip_slots() { SlotGate::Skipped } else { SlotGate::Respected },
            at: now_epoch_secs(),
        };
        take!(self, params, results, IssueAction::Start(start))
    }

    async fn pause(
        self: Rc<Self>,
        params: fc::issue_control::PauseParams,
        mut results: fc::issue_control::PauseResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueAction::Pause)
    }

    async fn resume(
        self: Rc<Self>,
        params: fc::issue_control::ResumeParams,
        mut results: fc::issue_control::ResumeResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueAction::Resume)
    }

    async fn hold(
        self: Rc<Self>,
        params: fc::issue_control::HoldParams,
        mut results: fc::issue_control::HoldResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueAction::Hold)
    }

    async fn release(
        self: Rc<Self>,
        params: fc::issue_control::ReleaseParams,
        mut results: fc::issue_control::ReleaseResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueAction::Release)
    }

    async fn add_to_queue(
        self: Rc<Self>,
        params: fc::issue_control::AddToQueueParams,
        mut results: fc::issue_control::AddToQueueResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueAction::AddToQueue)
    }

    async fn remove_from_queue(
        self: Rc<Self>,
        params: fc::issue_control::RemoveFromQueueParams,
        mut results: fc::issue_control::RemoveFromQueueResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueAction::RemoveFromQueue)
    }

    async fn bring_back_removed(
        self: Rc<Self>,
        params: fc::issue_control::BringBackRemovedParams,
        mut results: fc::issue_control::BringBackRemovedResults,
    ) -> capnp::Result<()> {
        let project = params.get()?.get_project()?.to_string()?;
        let changes = self.control.bring_back_removed(project).await?;
        let mut listed = results.get().init_changes(list_len(changes.len()));
        for (index, change) in (0..).zip(changes) {
            listed.set(index, change);
        }
        Ok(())
    }

    async fn undo(
        self: Rc<Self>,
        params: fc::issue_control::UndoParams,
        _results: fc::issue_control::UndoResults,
    ) -> capnp::Result<()> {
        Ok(self.control.undo(params.get()?.get_change()).await?)
    }

    async fn send_again(
        self: Rc<Self>,
        params: fc::issue_control::SendAgainParams,
        _results: fc::issue_control::SendAgainResults,
    ) -> capnp::Result<()> {
        Ok(self.control.send_again(params.get()?.get_change()).await?)
    }

    async fn changes(
        self: Rc<Self>,
        _params: fc::issue_control::ChangesParams,
        mut results: fc::issue_control::ChangesResults,
    ) -> capnp::Result<()> {
        let changes = self.control.changes().await?;
        write_list(results.get().init_changes(list_len(changes.len())), &changes, write_issue_change);
        Ok(())
    }

    async fn outside_queue(
        self: Rc<Self>,
        params: fc::issue_control::OutsideQueueParams,
        mut results: fc::issue_control::OutsideQueueResults,
    ) -> capnp::Result<()> {
        let query = params.get()?.get_query()?.to_string()?;
        let issues = self.control.outside_queue(&query).await?;
        write_list(results.get().init_issues(list_len(issues.len())), &issues, write_issue_outside_queue);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
