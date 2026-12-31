//! The `PullRequestControl` capability: the operator approves a held pull request or sends it back to its agent. Each action
//! applies when its undo time ends, and nothing reaches the forge before.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use capnp::capability::Rc;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::pull_request_control::{PullRequestAction, PullRequestChangeState, RecentPullRequestChange};
use egregore_contracts::time::{as_ms, now_ms};
use egregore_contracts::wire::pull_request_control::write_pull_request_change;
use egregore_contracts::wire::{list_len, write_list};
use egregore_factory_ledger::{SqliteLedger, StateReader};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    PullRequestChange, PullRequestChangeStore as _, PullRequestChanges, ShownPullRequest, UndoTime,
};
use egregore_factory_workflows::operator_work::HeldForOperator;
use egregore_factory_workflows::work_registry::{WorkRegistry, pull_request_work_id};
use egregore_swarm_server::SwarmHandle;

use crate::off_thread::{off_thread, read_state, with_ledger};
use crate::operator_login::{HEAD_CHANGED, OperatorLogins};
use crate::taking::Taking;
use crate::wiring::now_epoch_secs;
use crate::work_viewer::not_read;

/// Why a change that an earlier daemon left behind is not applied.
const DAEMON_STOPPED: &str = "The daemon stopped before this was done.";
/// How often a write to the ledger is tried before a daemon that starts or stops gives it up.
const LEDGER_TRIES: u32 = 5;
const RETRY: Duration = Duration::from_secs(1);

/// What `PullRequestControl` works with.
#[derive(Clone)]
pub(crate) struct PullRequestControlSources {
    pub(crate) registry: WorkRegistry,
    pub(crate) swarm: SwarmHandle,
    pub(crate) db_path: PathBuf,
    pub(crate) logins: OperatorLogins,
}

/// Takes the operator's actions on held pull requests. Runs on a `LocalSet`, whose tasks end the undo times.
#[derive(Clone)]
pub(crate) struct PullRequestControl {
    sources: Rc<PullRequestControlSources>,
    taking: Rc<Cell<Taking>>,
    /// Held while a change is applied, so that [`PullRequestControl::finish`] waits for a review that is being posted.
    applying: Rc<tokio::sync::Mutex<()>>,
}

impl PullRequestControl {
    /// Returns a control that refuses every action until [`PullRequestControl::open`].
    pub(crate) fn new(sources: PullRequestControlSources) -> Self {
        Self { sources: Rc::new(sources), taking: Rc::new(Cell::new(Taking::Starting)), applying: Rc::default() }
    }

    pub(crate) fn client(&self) -> fc::pull_request_control::Client {
        capnp_rpc::new_client(PullRequestControlServer { control: self.clone() })
    }

    /// Marks what an earlier daemon left behind as not applied, then takes new actions. Call it only once no other daemon
    /// runs.
    pub(crate) async fn open(&self) {
        self.write("read the changes of pull requests", |ledger| {
            ledger.refuse_unfinished_pull_request_changes(DAEMON_STOPPED)
        })
        .await;
        self.taking.set(Taking::Open);
    }

    /// Takes no more actions, then applies every change that waits.
    pub(crate) async fn finish(&self) {
        // Set this before the first await, so that no action comes after the changes are listed.
        self.taking.set(Taking::Stopping);
        let changes = self.stored().await;
        let Some(changes) = self.report("read the changes of pull requests", changes) else { return };
        for change in changes.into_values().filter(|change| change.state == PullRequestChangeState::Waiting) {
            self.settle(change.id).await;
        }
        drop(self.applying.lock().await);
    }

    /// Takes `action` on the held pull request `work`, whose head the window showed as `revision`, and returns the change.
    async fn act(&self, work: &str, revision: &str, action: PullRequestAction) -> Result<u64> {
        self.taking.get().check_open()?;
        let shown = self.require_takable(work, revision, action).await?;
        // Start the undo time here, since the forge can answer late.
        let undo = self.undo_time();
        let change = self.with_ledger(move |ledger| ledger.change_pull_request(&shown, action, undo)).await?;
        self.follow(&change)?;
        Ok(change.id)
    }

    /// Returns the version of `work` that the daemon last read, or an error that says why `action` cannot be taken on
    /// `revision`.
    async fn require_takable(&self, work: &str, revision: &str, action: PullRequestAction) -> Result<ShownPullRequest> {
        let HeldForOperator { shown, no_agent, .. } = self.held(work, revision)?;
        match (action, no_agent) {
            (PullRequestAction::Approve, _) => {
                let (logins, repo) = (Arc::clone(&self.sources.logins), shown.repo.clone());
                off_thread(move || logins(&repo)?.check()).await?;
            }
            (PullRequestAction::SendBack, Some(why)) => {
                return Err(Error::Validation(format!("No agent can take it back: {why}.")));
            }
            (PullRequestAction::SendBack, None) => {}
        }
        Ok(shown)
    }

    /// Returns `work` as the daemon last read it, if it is still held at `revision`.
    fn held(&self, work: &str, revision: &str) -> Result<HeldForOperator> {
        let held = self.sources.registry.held_pull_request(work).ok_or_else(not_read)?;
        held.filter(|held| held.shown.head_sha == revision).ok_or_else(|| Error::Validation(HEAD_CHANGED.to_owned()))
    }

    /// Undoes a change that waits, or forgets one that was not applied.
    async fn undo(&self, id: u64) -> Result<()> {
        self.with_ledger(move |ledger| ledger.undo_pull_request_change(id)).await?;
        self.sources.swarm.request_look()
    }

    async fn send_again(&self, id: u64) -> Result<()> {
        self.taking.get().check_open()?;
        // The ledger refuses an ID that it does not hold.
        if let Some(PullRequestChange { pull_request, action, .. }) =
            self.stored().await?.into_values().find(|change| change.id == id)
        {
            self.require_takable(&work_of(&pull_request), &pull_request.head_sha, action).await?;
        }
        let undo = self.undo_time();
        let change = self.with_ledger(move |ledger| ledger.send_pull_request_change_again(id, undo)).await?;
        self.follow(&change)
    }

    /// Returns the changes that wait or that the daemon applies now, and those not applied, from the oldest.
    async fn changes(&self) -> Result<Vec<RecentPullRequestChange>> {
        let stored = self.stored().await?.into_values();
        let unfinished = stored.filter(|change| change.state != PullRequestChangeState::Applied);
        let mut changes: Vec<_> = unfinished.map(recent_change).collect();
        changes.sort_by_key(|change| change.id);
        Ok(changes)
    }

    /// Applies `change` once its undo time ends.
    fn follow(&self, change: &PullRequestChange) -> Result<()> {
        let (control, id) = (self.clone(), change.id);
        let undo_time = Duration::from_millis(change.undo_until_ms.saturating_sub(now_ms()));
        drop(tokio::task::spawn_local(async move {
            tokio::time::sleep(undo_time).await;
            control.settle(id).await;
        }));
        self.sources.swarm.request_look()
    }

    /// Applies the change `id` if it still waits. A change that fails is not tried again, since the operator may have
    /// answered on the forge meanwhile.
    async fn settle(&self, id: u64) {
        let applying = self.applying.lock().await;
        let taken = self.write("change a pull request", move |ledger| ledger.take_up_pull_request_change(id)).await;
        let Some(change) = taken.flatten() else { return };
        match self.apply(&change).await {
            Ok(()) => {
                let now = now_epoch_secs();
                self.write("change a pull request", move |ledger| ledger.conclude_pull_request_change(id, now)).await;
            }
            Err(error) => {
                (self.sources.swarm.log_failure)("change a pull request", &error);
                let reason = without_kind(error);
                let refuse = move |ledger: &SqliteLedger| ledger.refuse_pull_request_change(id, &reason);
                self.write("change a pull request", refuse).await;
            }
        }
        drop(applying);
        self.report("ask for a pass", self.sources.swarm.request_look());
    }

    async fn apply(&self, change: &PullRequestChange) -> Result<()> {
        let shown = change.pull_request.clone();
        self.held(&work_of(&shown), &shown.head_sha)?;
        match change.action {
            PullRequestAction::Approve => {
                let logins = Arc::clone(&self.sources.logins);
                off_thread(move || logins(&shown.repo)?.approve(&shown)).await
            }
            // The next pass hands it to an agent.
            PullRequestAction::SendBack => Ok(()),
        }
    }

    async fn stored(&self) -> Result<PullRequestChanges> {
        read_state(&self.sources.db_path, StateReader::pull_request_changes).await
    }

    /// Runs `write` until the ledger takes it. Logs each failure. A daemon that starts or stops gives up after
    /// [`LEDGER_TRIES`], since the next one marks what is unfinished as not applied.
    async fn write<T: Send + 'static>(
        &self,
        call: &str,
        write: impl Fn(&SqliteLedger) -> Result<T> + Clone + Send + 'static,
    ) -> Option<T> {
        let mut tries = 0_u32;
        loop {
            if let Some(written) = self.report(call, self.with_ledger(write.clone()).await) {
                return Some(written);
            }
            tries = tries.saturating_add(1);
            if tries >= LEDGER_TRIES && self.taking.get() != Taking::Open {
                return None;
            }
            tokio::time::sleep(RETRY).await;
        }
    }

    async fn with_ledger<T: Send + 'static>(
        &self,
        run: impl FnOnce(&SqliteLedger) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        with_ledger(&self.sources.db_path, run).await
    }

    fn undo_time(&self) -> UndoTime {
        UndoTime { from_ms: now_ms(), length_ms: as_ms((self.sources.swarm.undo_time)()) }
    }

    /// Returns what `done` holds, or logs its error, which no caller waits for.
    fn report<T>(&self, call: &str, done: Result<T>) -> Option<T> {
        done.inspect_err(|error| (self.sources.swarm.log_failure)(call, error)).ok()
    }
}

/// Returns the message of `error` as the window shows it after `Not applied`.
fn without_kind(error: Error) -> String {
    if let Error::Validation(reason) | Error::Forge(reason) = error { reason } else { error.into_reason() }
}

fn work_of(shown: &ShownPullRequest) -> String {
    pull_request_work_id(&shown.repo, shown.number)
}

fn recent_change(change: PullRequestChange) -> RecentPullRequestChange {
    let shown = change.pull_request;
    RecentPullRequestChange {
        id: change.id,
        work: work_of(&shown),
        project: shown.repo.to_string(),
        pull_request: format!("#{}", shown.number),
        issue: shown.issue.map(|issue| issue.to_string()),
        action: change.action,
        undo_until_ms: change.undo_until_ms,
        undo_ms: change.undo_ms,
        state: change.state,
    }
}

struct PullRequestControlServer {
    control: PullRequestControl,
}

/// Answers a call on a held pull request with the change that `$action` makes.
macro_rules! take {
    ($self:ident, $params:ident, $results:ident, $action:expr) => {{
        let asked = $params.get()?;
        let (work, revision) = (asked.get_work()?.to_str()?, asked.get_revision()?.to_str()?);
        $results.get().set_change($self.control.act(work, revision, $action).await?);
        Ok(())
    }};
}

impl fc::pull_request_control::Server for PullRequestControlServer {
    async fn approve(
        self: Rc<Self>,
        params: fc::pull_request_control::ApproveParams,
        mut results: fc::pull_request_control::ApproveResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, PullRequestAction::Approve)
    }

    async fn send_back(
        self: Rc<Self>,
        params: fc::pull_request_control::SendBackParams,
        mut results: fc::pull_request_control::SendBackResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, PullRequestAction::SendBack)
    }

    async fn undo(
        self: Rc<Self>,
        params: fc::pull_request_control::UndoParams,
        _results: fc::pull_request_control::UndoResults,
    ) -> capnp::Result<()> {
        Ok(self.control.undo(params.get()?.get_change()).await?)
    }

    async fn send_again(
        self: Rc<Self>,
        params: fc::pull_request_control::SendAgainParams,
        _results: fc::pull_request_control::SendAgainResults,
    ) -> capnp::Result<()> {
        Ok(self.control.send_again(params.get()?.get_change()).await?)
    }

    async fn changes(
        self: Rc<Self>,
        _params: fc::pull_request_control::ChangesParams,
        mut results: fc::pull_request_control::ChangesResults,
    ) -> capnp::Result<()> {
        let changes = self.control.changes().await?;
        write_list(results.get().init_changes(list_len(changes.len())), &changes, write_pull_request_change);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
