//! Tracker for a Forgejo repository, whose issue stage lives in the ledger stage store.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use egregore_contracts::queue::QueueChoices;
use egregore_factory_rules::config::{TrackerKind, TriageOnFail};
use egregore_factory_rules::daemon::{QueuedIssue, Stage};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::LabelNames;
use egregore_factory_rules::ports::{
    ClosedIssue, FinishedIssues, FoundIssues, IssueDraft, IssueId, IssueReadinessState, IssueState, IssueTracker,
    IssueTransition, RelatedIssue, SentBackBy, StageStore, TrackedIssue, TrackerIssue, TriageFeedback,
};
use egregore_factory_rules::queue::{AssigneeTerm, QueueFilter};

use egregore_factory_rules::triage::issue_rules::IssueType;

use super::ForgejoAdapter;
use super::types::ForgejoIssue;
use crate::offered_issue::{OfferedIssue, choices, issue_count};
use crate::updated_issue::issue_state;

/// Wraps a [`ForgejoAdapter`] with the ledger's stage store, so its issues carry the stage Forgejo cannot hold.
pub struct StagedForgejoTracker {
    inner: ForgejoAdapter,
    stages: Arc<dyn StageStore>,
}

impl fmt::Debug for StagedForgejoTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StagedForgejoTracker").field("inner", &self.inner).finish_non_exhaustive()
    }
}

impl StagedForgejoTracker {
    /// Wraps `inner`, reading and writing its issues' stages in `stages`.
    #[must_use]
    pub fn new(inner: ForgejoAdapter, stages: Arc<dyn StageStore>) -> Self {
        Self { inner, stages }
    }

    fn recorded(&self) -> Result<BTreeMap<IssueId, Stage>> {
        self.stages.stages(&self.inner.repo, TrackerKind::Forgejo)
    }

    fn stage_of(&self, stages: &BTreeMap<IssueId, Stage>, number: u64) -> Stage {
        stages.get(&IssueId::Forgejo(number)).copied().unwrap_or(Stage::Triage)
    }

    fn set(&self, number: u64, stage: Stage) -> Result<IssueTransition> {
        self.stages.set_stage(&self.inner.repo, &IssueId::Forgejo(number), stage)?;
        Ok(IssueTransition::State { to: stage.as_str().to_owned() })
    }
}

impl IssueTracker for StagedForgejoTracker {
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue> {
        let number = ForgejoAdapter::require_number(id)?;
        let raw = self.inner.issue(number)?;
        let stage = if raw.is_closed() { Stage::Closed } else { self.stage_of(&self.recorded()?, number) };
        let readiness_state = match stage {
            Stage::Triage => IssueReadinessState::ReadyForTriage,
            Stage::UnderSpecified => outside_triage(Stage::UnderSpecified),
            Stage::Ready => outside_triage(Stage::Ready),
            Stage::InProgress => outside_triage(Stage::InProgress),
            Stage::InReview => outside_triage(Stage::InReview),
            Stage::Closed => outside_triage(Stage::Closed),
        };
        let labels = raw.label_names();
        Ok(TrackerIssue {
            id: IssueId::Forgejo(number),
            title: raw.title,
            body: raw.body,
            readiness_state,
            // Forgejo has no issue type field, so a label holds the type.
            issue_type: IssueType::from_labels(&labels),
            labels,
            comments: self.inner.issue_comments(number)?,
            open_blockers: self.inner.open_blockers(number)?,
        })
    }

    fn list_issues_updated_since(&self, since: Option<u64>) -> Result<Vec<TrackedIssue>> {
        self.inner.issues_updated_since(since)
    }

    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
        let stages = self.recorded()?;
        let daemon = self.inner.current_user()?;
        let raw = self.inner.queue.raw();
        let mut issues = self.inner.open_issues(raw)?;
        issues.sort_by_key(|issue| issue.number);
        let mut queued = Vec::new();
        for issue in issues {
            let stage = self.stage_of(&stages, issue.number);
            let claimed = matches!(stage, Stage::InProgress | Stage::InReview);
            let admitted = TrackerKind::Forgejo.queue_stages().contains(&stage)
                && admits(&issue, &self.inner.queue, &daemon, &self.inner.maintainer, &self.inner.labels);
            if !claimed && !admitted {
                continue;
            }
            let open_blockers = self.inner.open_blockers(issue.number)?;
            queued.push(queued_issue(&self.inner.repo, issue, stage, open_blockers, &self.inner.labels));
        }
        Ok(queued)
    }

    fn find_issues(&self, issues: &BTreeSet<IssueId>) -> Result<FoundIssues> {
        let mut found = FoundIssues::default();
        if issues.is_empty() {
            return Ok(found);
        }
        let stages = self.recorded()?;
        for id in issues {
            let number = ForgejoAdapter::require_number(id)?;
            let Some(issue) = self.inner.known_issue(number)? else {
                continue;
            };
            if issue.is_closed() || issue.pull_request.is_some() {
                continue;
            }
            let open_blockers = self.inner.open_blockers(number)?;
            // An issue that the ledger knows no stage of waits for triage already.
            let stage = self.stage_of(&stages, number);
            found.push(Some(stage), queued_issue(&self.inner.repo, issue, stage, open_blockers, &self.inner.labels));
        }
        Ok(found)
    }

    fn issues_passing_filter(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeSet<IssueId>> {
        let wanted = issues.iter().map(ForgejoAdapter::require_number).collect::<Result<BTreeSet<u64>>>()?;
        if wanted.is_empty() {
            return Ok(BTreeSet::new());
        }
        let ForgejoAdapter { queue, maintainer, labels, .. } = &self.inner;
        let daemon = self.inner.current_user()?;
        let open = self.inner.open_issues(queue.raw())?.into_iter();
        Ok(open
            .filter(|issue| wanted.contains(&issue.number) && admits(issue, queue, &daemon, maintainer, labels))
            .map(|issue| IssueId::Forgejo(issue.number))
            .collect())
    }

    fn count_passing_filter(&self) -> Result<u32> {
        let ForgejoAdapter { queue, maintainer, labels, .. } = &self.inner;
        let daemon = self.inner.current_user()?;
        let open = self.inner.open_issues(queue.raw())?;
        issue_count(open.iter().filter(|issue| admits(issue, queue, &daemon, maintainer, labels)).count())
    }

    fn queue_choices(&self) -> Result<QueueChoices> {
        let offered = self
            .inner
            .open_issues(None)?
            .into_iter()
            .map(|issue| OfferedIssue { labels: issue.label_names(), creator: issue.user.map(|user| user.login) });
        choices(offered, Vec::new())
    }

    fn issue_states_among(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeMap<IssueId, IssueState>> {
        let mut states = BTreeMap::new();
        for id in issues {
            let issue = self.inner.known_issue(ForgejoAdapter::require_number(id)?)?;
            if let Some(issue) = issue.filter(|issue| issue.pull_request.is_none()) {
                states.insert(id.clone(), issue_state(&issue.state));
            }
        }
        Ok(states)
    }

    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>> {
        let stages = self.recorded()?;
        Ok(self
            .inner
            .closed_issues()?
            .into_iter()
            .filter(|issue| stages.contains_key(&IssueId::Forgejo(issue.number)))
            .map(|issue| ClosedIssue {
                id: IssueId::Forgejo(issue.number),
                closed_at: issue.closed_at.unwrap_or_default(),
                labels: Vec::new(),
            })
            .collect())
    }

    fn release_issue(&self, id: &IssueId, _labels: &[String]) -> Result<()> {
        let number = ForgejoAdapter::require_number(id)?;
        self.stages.clear_stage(&self.inner.repo, id)?;
        self.inner.assign(number, None)
    }

    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition> {
        let number = ForgejoAdapter::require_number(id)?;
        let login = self.inner.current_user()?;
        self.inner.assign(number, Some(&login))?;
        self.set(number, Stage::InProgress)
    }

    fn mark_ready(&self, id: &IssueId, note: Option<&str>) -> Result<()> {
        let number = ForgejoAdapter::require_number(id)?;
        self.set(number, Stage::Ready)?;
        match note {
            Some(note) => self.inner.upsert_feedback_note(number, &crate::feedback::ready(note)),
            None => Ok(()),
        }
    }

    /// Records the stage instead of clearing it, because an issue with no recorded stage is offered to triage.
    fn return_to_backlog(&self, id: &IssueId) -> Result<IssueTransition> {
        let number = ForgejoAdapter::require_number(id)?;
        self.inner.assign(number, None)?;
        self.set(number, Stage::UnderSpecified)
    }

    fn mark_not_ready(&self, id: &IssueId, by: SentBackBy, reasons: &[String], on_fail: TriageOnFail) -> Result<()> {
        let number = ForgejoAdapter::require_number(id)?;
        // The ledger is the only marker Forgejo has, so a failed verdict always holds the issue out of the queue.
        self.set(number, Stage::UnderSpecified)?;
        if !on_fail.comments() {
            return Ok(());
        }
        let body = crate::feedback::sent_back(by, "moved this issue back for refinement", reasons);
        self.inner.upsert_feedback_note(number, &body)
    }

    fn under_specified_status(&self) -> &str {
        Stage::UnderSpecified.as_str()
    }

    /// Returns nothing: the daemon triages Forgejo issues, so the ledger has the verdict.
    fn triage_feedback(&self, _id: &IssueId) -> Result<Option<TriageFeedback>> {
        Ok(None)
    }

    fn comment_on_issue(&self, id: &IssueId, body: &str) -> Result<()> {
        self.inner.post_comment(ForgejoAdapter::require_number(id)?, body)
    }

    fn close_as_solved(&self, id: &IssueId, comment: &str) -> Result<()> {
        let number = ForgejoAdapter::require_number(id)?;
        self.inner.post_comment(number, comment)?;
        self.inner.add_labels(number, &[self.inner.labels.duplicate()])?;
        self.inner.set_state(number, "closed")?;
        self.stages.clear_stage(&self.inner.repo, id)
    }

    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition> {
        let number = ForgejoAdapter::require_number(id)?;
        if stage == Stage::InReview {
            return Err(Error::Tracker(format!("Forgejo issue {}#{number} holds no review stage", self.inner.repo)));
        }
        if stage == Stage::Closed {
            self.inner.set_state(number, "closed")?;
            self.stages.clear_stage(&self.inner.repo, id)?;
            return Ok(IssueTransition::State { to: Stage::Closed.as_str().to_owned() });
        }
        self.set(number, stage)
    }

    fn revert_stage(&self, id: &IssueId, to: Stage, note: &str) -> Result<IssueTransition> {
        let transition = self.set_stage(id, to)?;
        self.inner.post_comment(ForgejoAdapter::require_number(id)?, note)?;
        Ok(transition)
    }

    fn create_issue(&self, draft: &IssueDraft) -> Result<IssueId> {
        let mut labels = self.label_names_for(draft);
        labels.sort_unstable();
        labels.dedup();
        let ids = if labels.is_empty() {
            Vec::new()
        } else {
            let names: Vec<&str> = labels.iter().map(String::as_str).collect();
            self.inner.label_ids_creating(&names)?
        };
        let path = format!("{}/issues", self.inner.encoded_repo());
        let payload = serde_json::json!({
            "title": draft.title,
            "body": draft.body,
            "labels": ids,
        });
        let created: super::types::ForgejoCreatedIssue = self.inner.rest_post(&path, &payload)?;
        let stage = if draft.ready_for_triage { Stage::Triage } else { Stage::UnderSpecified };
        self.stages.set_stage(&self.inner.repo, &IssueId::Forgejo(created.number), stage)?;
        Ok(IssueId::Forgejo(created.number))
    }

    fn list_blocking_relations(&self, finished: FinishedIssues) -> Result<Vec<RelatedIssue>> {
        let stages = self.recorded()?;
        let mut listed = self.inner.open_issues(None)?;
        if finished == FinishedIssues::All {
            listed.extend(self.inner.closed_issues()?);
        }
        let mut related = Vec::new();
        for issue in &listed {
            let node = self.inner.related_issue(issue, &stages)?;
            related.push(node);
        }
        let mut seen: BTreeSet<String> = related.iter().map(|issue| issue.key.clone()).collect();
        for issue in listed {
            for dependency in self.inner.dependencies(issue.number)? {
                let node = self.inner.related_issue(&dependency, &stages)?;
                if seen.insert(node.key.clone()) {
                    related.push(node);
                }
            }
        }
        Ok(related)
    }
}

impl StagedForgejoTracker {
    fn label_names_for(&self, draft: &IssueDraft) -> Vec<String> {
        let mut labels = draft.labels.clone();
        if let Some(priority) = self.inner.labels.priority(draft.priority) {
            labels.push(priority.to_owned());
        }
        labels.extend(draft.issue_type.iter().map(|issue_type| issue_type.as_str().to_owned()));
        labels
    }
}

fn outside_triage(stage: Stage) -> IssueReadinessState {
    IssueReadinessState::OutsideTriageStage(format!("is in the `{}` stage, not the triage stage", stage.as_str()))
}

fn queued_issue(
    repo: &egregore_factory_rules::ports::RepoId,
    issue: ForgejoIssue,
    stage: Stage,
    open_blockers: Vec<String>,
    names: &LabelNames,
) -> QueuedIssue {
    let labels = issue.label_names();
    QueuedIssue {
        repo: repo.clone(),
        issue_id: IssueId::Forgejo(issue.number),
        stage,
        title: issue.title,
        priority: names.from_labels(labels.iter().map(String::as_str)),
        issue_type: IssueType::from_labels(&labels),
        labels,
        created_at: issue.created_at,
        branch_hint: None,
        open_blockers,
        stage_actor: None,
        previous_stage: None,
        label_actors: Vec::new(),
    }
}

/// Returns whether `issue` passes the queue filter, which Forgejo's issue list cannot express on its own.
fn admits(issue: &ForgejoIssue, filter: &QueueFilter, daemon: &str, maintainer: &str, names: &LabelNames) -> bool {
    let labels = issue.label_names();
    if filter.labels().iter().any(|label| !labels.contains(label)) {
        return false;
    }
    if labels.iter().any(|label| filter.excluded_labels().contains(label)) {
        return false;
    }
    if !filter.priorities().is_empty() {
        let priority = names.from_labels(labels.iter().map(String::as_str));
        if !filter.priorities().contains(&priority) {
            return false;
        }
    }
    if let Some(creator) = filter.creator()
        && issue.user.as_ref().is_none_or(|user| !user.login.eq_ignore_ascii_case(creator))
    {
        return false;
    }
    let assignees = issue.assignee_logins();
    filter.assignee_terms(Some(daemon), Some(maintainer)).iter().any(|term| match term {
        AssigneeTerm::Nobody => assignees.is_empty(),
        AssigneeTerm::User(login) => assignees.iter().any(|assignee| assignee.eq_ignore_ascii_case(login)),
        AssigneeTerm::Daemon => assignees.iter().any(|assignee| assignee.eq_ignore_ascii_case(daemon)),
    })
}
