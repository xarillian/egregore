//! The part of the fake that takes the operator's actions on held pull requests. A pull request that an action was taken on
//! no longer waits for the operator, as with the real daemon at the next read. It applies nothing when an undo time ends.
use super::{Answers, FakeDaemon, Server, refused};
use capnp::capability::Rc;
use egregore_client::{
    PullRequestAction, PullRequestChangeState, RecentPullRequestChange, WorkForOperator, factory_capnp as fc,
};
use egregore_contracts::wire::{list_len, pull_request_control::write_pull_request_change, text_str, write_list};

/// How long a change can be undone, in milliseconds.
const UNDO_MS: u64 = 3_600_000;

/// What the fake keeps about the operator's actions on held pull requests.
#[derive(Default)]
pub(crate) struct FakePullRequestControl {
    pub(crate) changes: Vec<RecentPullRequestChange>,
    /// The pull request that each change took from the list of what waits.
    taken: Vec<(u64, WorkForOperator)>,
}

impl FakeDaemon {
    /// Lists `work` as one whose approval the forge refused for `reason`.
    pub(crate) fn refuse_approval(&self, work: &WorkForOperator, reason: &str) {
        let mut answers = self.answers();
        let id = answers.record_pull_request(work, PullRequestAction::Approve);
        answers.pull_request_change(id).state = PullRequestChangeState::NotApplied { reason: reason.into() };
    }

    /// Undoes the last change of a pull request, as the undo bar does.
    pub(crate) fn undo_newest_pull_request_change(&self) {
        let mut answers = self.answers();
        let id = answers.pull_request_control.changes.last().unwrap().id;
        answers.undo_pull_request_change(id).unwrap();
    }
}

impl Answers {
    fn pull_request_change(&mut self, id: u64) -> &mut RecentPullRequestChange {
        self.pull_request_control.changes.iter_mut().find(|change| change.id == id).unwrap()
    }

    fn record_pull_request(&mut self, work: &WorkForOperator, action: PullRequestAction) -> u64 {
        let id = self.pull_request_control.changes.last().map_or(1, |change| change.id + 1);
        self.pull_request_control.changes.push(RecentPullRequestChange {
            id,
            work: work.id.clone(),
            project: work.project.clone(),
            pull_request: work.key.clone(),
            issue: work.issue.as_deref().map(|issue| issue[issue.find('#').unwrap()..].to_owned()),
            action,
            undo_until_ms: crate::model::now_ms() + UNDO_MS,
            undo_ms: UNDO_MS,
            state: PullRequestChangeState::Waiting,
        });
        id
    }

    fn change_pull_request(&mut self, work: &str, action: PullRequestAction) -> capnp::Result<u64> {
        if let Some(reason) = &self.refusal {
            return Err(refused(reason));
        }
        let waiting = self.for_operator.get_or_insert_default();
        let Some(at) = waiting.iter().position(|waiting| waiting.id == work) else {
            return Err(refused("It no longer waits for you."));
        };
        let taken = waiting.remove(at);
        let id = self.record_pull_request(&taken, action);
        self.pull_request_control.taken.push((id, taken));
        Ok(id)
    }

    fn undo_pull_request_change(&mut self, id: u64) -> capnp::Result<()> {
        let Some(at) = self.pull_request_control.changes.iter().position(|change| change.id == id) else {
            return Err(refused("This can no longer be undone."));
        };
        self.pull_request_control.changes.remove(at);
        let taken = self.pull_request_control.taken.extract_if(.., |(change, _)| *change == id);
        self.for_operator.get_or_insert_default().extend(taken.map(|(_, work)| work));
        Ok(())
    }
}

/// Answers a call that takes a held pull request at the revision that the operator saw, noted as `$name`.
macro_rules! take {
    ($self:ident, $params:ident, $results:ident, $name:literal, $action:expr) => {{
        let params = $params.get()?;
        let (work, revision) = (text_str(params.get_work()?)?.to_owned(), text_str(params.get_revision()?)?);
        let mut answers = $self.0.lock().unwrap();
        answers.asked.push(format!("{} {work} {revision}", $name));
        $results.get().set_change(answers.change_pull_request(&work, $action)?);
        Ok(())
    }};
}

impl fc::pull_request_control::Server for Server {
    async fn approve(
        self: Rc<Self>,
        params: fc::pull_request_control::ApproveParams,
        mut results: fc::pull_request_control::ApproveResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, "approve_pull_request", PullRequestAction::Approve)
    }

    async fn send_back(
        self: Rc<Self>,
        params: fc::pull_request_control::SendBackParams,
        mut results: fc::pull_request_control::SendBackResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, "send_back_pull_request", PullRequestAction::SendBack)
    }

    async fn undo(
        self: Rc<Self>,
        params: fc::pull_request_control::UndoParams,
        _results: fc::pull_request_control::UndoResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_change();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("undo_pull_request_change {id}"));
        answers.undo_pull_request_change(id)
    }

    async fn send_again(
        self: Rc<Self>,
        params: fc::pull_request_control::SendAgainParams,
        _results: fc::pull_request_control::SendAgainResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_change();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("send_pull_request_change_again {id}"));
        let change = answers.pull_request_change(id);
        change.state = PullRequestChangeState::Waiting;
        change.undo_until_ms = crate::model::now_ms() + UNDO_MS;
        Ok(())
    }

    async fn changes(
        self: Rc<Self>,
        _params: fc::pull_request_control::ChangesParams,
        mut results: fc::pull_request_control::ChangesResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        answers.asked.push("pull_request_changes".into());
        let changes = &answers.pull_request_control.changes;
        write_list(results.get().init_changes(list_len(changes.len())), changes, write_pull_request_change);
        Ok(())
    }
}
