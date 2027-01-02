//! The part of the fake that takes the operator's actions on issues. It shows each action in the issues that it answers
//! with, as the real daemon does at the next read. It applies nothing when an undo time ends.
use super::{Answers, FakeDaemon, Server, bare_item, refused};
use capnp::capability::Rc;
use egregore_client::{
    IssueActionKind, IssueChangeState, IssueOutsideQueue, RecentIssueChange, Step, WaitsOn, WorkCondition, WorkIssue,
    WorkItem, factory_capnp as fc,
};
use egregore_contracts::wire::{
    issue_control::{write_issue_change, write_issue_outside_queue},
    list_len, text_str, write_list,
};

/// How long a change can be undone, in milliseconds.
const UNDO_MS: u64 = 3_600_000;

/// What the fake keeps about the operator's actions on issues.
#[derive(Default)]
pub(crate) struct FakeIssueControl {
    pub(crate) changes: Vec<RecentIssueChange>,
    /// The open issues that the queue does not list.
    pub(crate) outside: Vec<IssueOutsideQueue>,
    /// What each change can be undone to.
    before: Vec<(u64, Queue)>,
}

/// The issues the fake lists, whole and not, and those outside.
type Queue = (Option<Vec<WorkIssue>>, Vec<WorkItem>, Vec<IssueOutsideQueue>);

impl FakeDaemon {
    /// Lists `issue` as one that the fake did not apply before it stopped.
    pub(crate) fn leave_unapplied(&self, issue: &WorkIssue, action: IssueActionKind) {
        let mut answers = self.answers();
        let id = answers.record(issue.id.clone(), action);
        answers.issue_change(id).state = IssueChangeState::NotApplied;
    }
}

fn condition(name: &str, waits_on: WaitsOn) -> WorkCondition {
    WorkCondition { name: name.into(), reason: name.replace('_', " "), waits_on, until: None }
}

fn swap(issue: &mut WorkIssue, taken: IssueActionKind, offered: IssueActionKind) {
    issue.actions.retain(|action| *action != taken);
    issue.actions.insert(0, offered);
}

fn show(issue: &mut WorkIssue, action: IssueActionKind) {
    match action {
        IssueActionKind::Start => {
            issue.conditions = vec![condition("starting", WaitsOn::Egregore)];
            issue.actions.retain(|action| *action != IssueActionKind::Start);
        }
        IssueActionKind::Pause => {
            issue.conditions = vec![condition("paused_by_operator", WaitsOn::Operator)];
            swap(issue, IssueActionKind::Pause, IssueActionKind::Resume);
        }
        IssueActionKind::Hold => swap(issue, IssueActionKind::Hold, IssueActionKind::Release),
        IssueActionKind::Release => {
            issue.conditions.retain(|condition| condition.name != "held_by_operator");
            swap(issue, IssueActionKind::Release, IssueActionKind::Hold);
        }
        IssueActionKind::Resume
        | IssueActionKind::AddToQueue
        | IssueActionKind::RemoveFromQueue
        | IssueActionKind::BringBack => {}
    }
}

impl Answers {
    fn issue_change(&mut self, id: u64) -> &mut RecentIssueChange {
        self.issue_control.changes.iter_mut().find(|change| change.id == id).unwrap()
    }

    fn queue(&self) -> Queue {
        (self.issues.clone(), self.items.clone(), self.issue_control.outside.clone())
    }

    /// Records a change of the issue `work`, in place of the one before it, and returns its id.
    fn record(&mut self, work: String, action: IssueActionKind) -> u64 {
        let id = self.issue_control.before.last().map_or(1, |(id, _)| id + 1);
        let queue = self.queue();
        self.issue_control.before.push((id, queue));
        self.issue_control.changes.retain(|change| change.work != work);
        let at = work.find('#').unwrap();
        self.issue_control.changes.push(RecentIssueChange {
            id,
            project: work[..at].to_owned(),
            issue: work[at..].to_owned(),
            work,
            action,
            undo_until_ms: crate::model::now_ms() + UNDO_MS,
            undo_ms: UNDO_MS,
            state: if action.waits() { IssueChangeState::Waiting } else { IssueChangeState::Applied },
        });
        id
    }

    fn change_issue(&mut self, work: String, action: IssueActionKind) -> capnp::Result<u64> {
        if let Some(reason) = &self.refusal {
            return Err(refused(reason));
        }
        let id = self.record(work.clone(), action);
        match action {
            IssueActionKind::AddToQueue => self.list(&work),
            IssueActionKind::RemoveFromQueue => self.unlist(&work),
            action => {
                let whole = self.items.iter_mut().map(|item| &mut item.issue);
                let listed = self.issues.iter_mut().flatten().chain(whole);
                listed.filter(|issue| issue.id == work).for_each(|issue| show(issue, action));
            }
        }
        Ok(id)
    }

    fn list(&mut self, work: &str) {
        let at = self.issue_control.outside.iter().position(|issue| issue.id == work).unwrap();
        let IssueOutsideQueue { id, project, issue, title, .. } = self.issue_control.outside.remove(at);
        let added = WorkIssue {
            id,
            project,
            issue,
            unique_key: true,
            title: Some(title),
            priority: None,
            step: Step::Queued,
            conditions: vec![condition("just_added", WaitsOn::Egregore)],
            url: None,
            labels: Vec::new(),
            actions: vec![IssueActionKind::Start, IssueActionKind::Hold, IssueActionKind::RemoveFromQueue],
        };
        self.items.push(bare_item(added.clone()));
        self.issues.get_or_insert_default().push(added);
    }

    fn unlist(&mut self, work: &str) {
        let issues = self.issues.get_or_insert_default();
        let removed = issues.remove(issues.iter().position(|issue| issue.id == work).unwrap());
        self.items.retain(|item| item.issue.id != work);
        self.issue_control.outside.push(IssueOutsideQueue {
            id: removed.id,
            project: removed.project,
            issue: removed.issue,
            title: removed.title.unwrap(),
            is_removed: true,
        });
    }

    fn undo_issue_change(&mut self, id: u64) -> capnp::Result<()> {
        let Some(at) = self.issue_control.changes.iter().position(|change| change.id == id) else {
            return Err(refused("This can no longer be undone."));
        };
        self.issue_control.changes.remove(at);
        let (_, queue) = self.issue_control.before.iter().find(|(change, _)| *change == id).unwrap().clone();
        (self.issues, self.items, self.issue_control.outside) = queue;
        Ok(())
    }
}

/// Answers a call that takes only the ID of an issue with the change that `$action` makes.
macro_rules! take {
    ($self:ident, $params:ident, $results:ident, $action:expr) => {{
        let id = text_str($params.get()?.get_id()?)?.to_owned();
        let mut answers = $self.0.lock().unwrap();
        answers.asked.push(format!("change_issue {:?} {id}", $action));
        $results.get().set_change(answers.change_issue(id, $action)?);
        Ok(())
    }};
}

impl fc::issue_control::Server for Server {
    async fn start(
        self: Rc<Self>,
        params: fc::issue_control::StartParams,
        mut results: fc::issue_control::StartResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let id = text_str(params.get_id()?)?.to_owned();
        let skipped = [(params.get_skip_triage(), " triage"), (params.get_skip_slots(), " slots")];
        let skipped: String = skipped.into_iter().filter_map(|(is_skipped, gate)| is_skipped.then_some(gate)).collect();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("start_issue {id}{skipped}"));
        results.get().set_change(answers.change_issue(id, IssueActionKind::Start)?);
        Ok(())
    }

    async fn pause(
        self: Rc<Self>,
        params: fc::issue_control::PauseParams,
        mut results: fc::issue_control::PauseResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueActionKind::Pause)
    }

    async fn resume(
        self: Rc<Self>,
        params: fc::issue_control::ResumeParams,
        mut results: fc::issue_control::ResumeResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueActionKind::Resume)
    }

    async fn hold(
        self: Rc<Self>,
        params: fc::issue_control::HoldParams,
        mut results: fc::issue_control::HoldResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueActionKind::Hold)
    }

    async fn release(
        self: Rc<Self>,
        params: fc::issue_control::ReleaseParams,
        mut results: fc::issue_control::ReleaseResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueActionKind::Release)
    }

    async fn add_to_queue(
        self: Rc<Self>,
        params: fc::issue_control::AddToQueueParams,
        mut results: fc::issue_control::AddToQueueResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueActionKind::AddToQueue)
    }

    async fn remove_from_queue(
        self: Rc<Self>,
        params: fc::issue_control::RemoveFromQueueParams,
        mut results: fc::issue_control::RemoveFromQueueResults,
    ) -> capnp::Result<()> {
        take!(self, params, results, IssueActionKind::RemoveFromQueue)
    }

    async fn bring_back_removed(
        self: Rc<Self>,
        params: fc::issue_control::BringBackRemovedParams,
        mut results: fc::issue_control::BringBackRemovedResults,
    ) -> capnp::Result<()> {
        let project = text_str(params.get()?.get_project()?)?.to_owned();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("bring_back_removed {project}"));
        let removed = answers.issue_control.outside.iter().filter(|issue| issue.is_removed && issue.project == project);
        let removed: Vec<_> = removed.map(|issue| issue.id.clone()).collect();
        let changes: Vec<_> = removed.into_iter().map(|id| answers.record(id, IssueActionKind::BringBack)).collect();
        let of_project = |issue: &&mut IssueOutsideQueue| issue.project == project;
        answers.issue_control.outside.iter_mut().filter(of_project).for_each(|issue| issue.is_removed = false);
        let mut brought_back = results.get().init_changes(list_len(changes.len()));
        for (index, change) in (0..).zip(changes) {
            brought_back.set(index, change);
        }
        Ok(())
    }

    async fn undo(
        self: Rc<Self>,
        params: fc::issue_control::UndoParams,
        _results: fc::issue_control::UndoResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_change();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("undo_issue_change {id}"));
        answers.undo_issue_change(id)
    }

    async fn send_again(
        self: Rc<Self>,
        params: fc::issue_control::SendAgainParams,
        _results: fc::issue_control::SendAgainResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_change();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("send_issue_change_again {id}"));
        let change = answers.issue_change(id);
        change.state = IssueChangeState::Waiting;
        change.undo_until_ms = crate::model::now_ms() + UNDO_MS;
        Ok(())
    }

    async fn changes(
        self: Rc<Self>,
        _params: fc::issue_control::ChangesParams,
        mut results: fc::issue_control::ChangesResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        answers.asked.push("issue_changes".into());
        let changes = &answers.issue_control.changes;
        write_list(results.get().init_changes(list_len(changes.len())), changes, write_issue_change);
        Ok(())
    }

    async fn outside_queue(
        self: Rc<Self>,
        params: fc::issue_control::OutsideQueueParams,
        mut results: fc::issue_control::OutsideQueueResults,
    ) -> capnp::Result<()> {
        let query = text_str(params.get()?.get_query()?)?.to_lowercase();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("outside_queue {query}"));
        let is_found = |issue: &IssueOutsideQueue| {
            let text = format!("{} {}", issue.issue, issue.title).to_lowercase();
            query.split_whitespace().all(|word| text.contains(word))
        };
        let found: Vec<_> = answers.issue_control.outside.iter().filter(|issue| is_found(issue)).cloned().collect();
        write_list(results.get().init_issues(list_len(found.len())), &found, write_issue_outside_queue);
        Ok(())
    }
}
