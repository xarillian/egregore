use std::collections::{BTreeMap, BTreeSet};

use egregore_factory_rules::config::TriageOnFail;
use egregore_factory_rules::daemon::{QueuedIssue, Stage};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::EgregoreLabel;

use egregore_factory_rules::ports::{
    ClosedIssue, CommentAuthorKind, FinishedIssues, FoundIssues, IssueComment, IssueDraft, IssueId,
    IssueReadinessState, IssueState, IssueTracker, IssueTransition, RelatedIssue, SentBackBy, TrackedIssue,
    TrackerIssue, TriageFeedback,
};

use super::types::*;
use super::*;
use crate::http::encode_path_segment;
use crate::offered_issue::{choices, issue_count};
use crate::updated_issue::{UpdatedIssue, issue_state};
use egregore_contracts::pickup::PickupChoices;
use egregore_contracts::time::rfc3339_utc;

impl IssueTracker for GitLabAdapter {
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue> {
        let iid = Self::require_gitlab_iid(id)?;
        let project = self.encoded_project();
        let issue_path = format!("/projects/{project}/issues/{iid}");
        let raw: GitLabIssue = self.rest_get(&issue_path)?;

        let notes_path = format!("/projects/{project}/issues/{iid}/notes?per_page=100");
        let notes: Vec<GitLabNote> = self.rest_get(&notes_path)?;
        let comments = notes
            .into_iter()
            .filter(|n| !n.system)
            .map(|n| IssueComment {
                author: n.author.username,
                body: n.body,
                created_at: n.created_at,
                author_kind: if n.author.bot == Some(true) { CommentAuthorKind::Bot } else { CommentAuthorKind::Human },
            })
            .collect();

        let readiness_state = if raw.is_closed() {
            IssueReadinessState::OutsideTriageStage("is closed".to_owned())
        } else if raw.labels.iter().any(|l| l == EgregoreLabel::Triage.name()) {
            IssueReadinessState::ReadyForTriage
        } else {
            IssueReadinessState::OutsideTriageStage(format!(
                "does not carry the `{}` label",
                EgregoreLabel::Triage.name()
            ))
        };

        let issue_type = infer_issue_type(&raw.labels, raw.issue_type.as_deref());
        let open_blockers = self.list_open_blockers(iid)?;

        Ok(TrackerIssue {
            id: IssueId::GitLab(raw.iid),
            title: raw.title,
            body: raw.description,
            readiness_state,
            labels: raw.labels,
            issue_type,
            comments,
            open_blockers,
        })
    }

    fn list_issues_updated_since(&self, since: Option<u64>) -> Result<Vec<TrackedIssue>> {
        let since = since.map(rfc3339_utc).transpose()?;
        let updated = since.map_or_else(String::new, |since| format!("&updated_after={}", encode_path_segment(&since)));
        let path = format!("/projects/{}/issues?scope=all&state=all{updated}", self.encoded_project());
        let issues: Vec<UpdatedIssue> = self.rest_pages(&path)?;
        issues.into_iter().map(|issue| issue.tracked(IssueId::GitLab)).collect()
    }

    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        let labelled = Stage::OPEN.into_iter().filter_map(|stage| Some((stage, stage.label()?)));
        let queries: Vec<String> = labelled.flat_map(|(stage, label)| self.listing_queries(stage, label)).collect();
        for query in queries {
            let raw: Vec<GitLabIssue> = self.issues_matching("opened", &query)?;
            for issue in raw {
                if !seen.insert(issue.iid) {
                    continue;
                }
                let Some(parsed_stage) = Stage::from_labels(issue.labels.iter().map(String::as_str)) else {
                    continue;
                };
                out.push(self.queued_issue(issue, parsed_stage)?);
            }
        }
        Ok(out)
    }

    fn find_issues(&self, issues: &BTreeSet<IssueId>) -> Result<FoundIssues> {
        let mut found = FoundIssues::default();
        if issues.is_empty() {
            return Ok(found);
        }
        let open: Vec<GitLabIssue> = self.issues_matching("opened", &iids_query(issues)?)?;
        for issue in open {
            let stage = Stage::from_labels(issue.labels.iter().map(String::as_str));
            found.push(stage, self.queued_issue(issue, stage.unwrap_or(Stage::Triage))?);
        }
        Ok(found)
    }

    fn issues_passing_pickup(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeSet<IssueId>> {
        let iids = iids_query(issues)?;
        let mut passing = BTreeSet::new();
        if iids.is_empty() {
            return Ok(passing);
        }
        for query in self.passing_queries(None) {
            let found: Vec<GitLabIssueIid> = self.issues_matching("opened", &format!("{query}&{iids}"))?;
            passing.extend(found.into_iter().map(|issue| IssueId::GitLab(issue.iid)));
        }
        Ok(passing)
    }

    fn count_passing_pickup(&self) -> Result<u32> {
        let mut passing = BTreeSet::new();
        for query in self.passing_queries(None) {
            let found: Vec<GitLabIssueIid> = self.rest_pages(&self.open_issues_path(Some(&query)))?;
            passing.extend(found.into_iter().map(|issue| issue.iid));
        }
        issue_count(passing.len())
    }

    fn pickup_choices(&self) -> Result<PickupChoices> {
        let issues: Vec<GitLabOfferedIssue> = self.rest_pages(&self.open_issues_path(None))?;
        choices(issues.into_iter().map(GitLabOfferedIssue::offered), Vec::new())
    }

    fn issue_states_among(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeMap<IssueId, IssueState>> {
        if issues.is_empty() {
            return Ok(BTreeMap::new());
        }
        let found: Vec<GitLabIssueState> = self.issues_matching("all", &iids_query(issues)?)?;
        Ok(found.into_iter().map(|issue| (IssueId::GitLab(issue.iid), issue_state(&issue.state))).collect())
    }

    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition> {
        let iid = Self::require_gitlab_iid(id)?;
        // The operator can start an issue at any stage.
        let removed = [EgregoreLabel::Triage, EgregoreLabel::UnderSpecified, EgregoreLabel::Implementation]
            .map(EgregoreLabel::name);
        let added = EgregoreLabel::InProgress.name();
        self.update_issue_labels(iid, &[added], &removed)?;
        Ok(IssueTransition::Labels { removed: removed.map(str::to_owned).to_vec(), added: vec![added.to_owned()] })
    }

    fn drop_claim(&self, id: &IssueId, note: &str) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        self.update_issue_labels(iid, &[], &[EgregoreLabel::InProgress.name()])?;
        self.post_note(iid, note)
    }

    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>> {
        let stage_labels = [EgregoreLabel::Implementation.name(), EgregoreLabel::InProgress.name()];
        let mut by_iid = BTreeMap::new();
        for label in stage_labels {
            let raw: Vec<GitLabClosedIssue> = self.issues_labelled("closed", label)?;
            by_iid.extend(raw.into_iter().map(|issue| (issue.iid, issue)));
        }
        Ok(by_iid
            .into_values()
            .map(|issue| ClosedIssue {
                id: IssueId::GitLab(issue.iid),
                closed_at: issue.closed_at,
                labels: issue.labels.into_iter().filter(|name| stage_labels.contains(&name.as_str())).collect(),
            })
            .collect())
    }

    fn release_issue(&self, id: &IssueId, labels: &[String]) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.update_issue_labels(iid, &[], &labels)
    }

    fn mark_ready(&self, id: &IssueId, note: Option<&str>) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        self.update_issue_labels(
            iid,
            &[EgregoreLabel::Implementation.name()],
            &[EgregoreLabel::Triage.name(), EgregoreLabel::UnderSpecified.name()],
        )?;
        match note {
            Some(note) => self.upsert_feedback_note(iid, &crate::feedback::ready(note)),
            None => Ok(()),
        }
    }

    fn mark_not_ready(&self, id: &IssueId, by: SentBackBy, reasons: &[String], on_fail: TriageOnFail) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        if on_fail.moves() {
            self.update_issue_labels(
                iid,
                &[EgregoreLabel::UnderSpecified.name()],
                &[EgregoreLabel::Triage.name(), EgregoreLabel::InProgress.name()],
            )?;
        }
        if !on_fail.comments() {
            return Ok(());
        }

        let action = if on_fail.moves() {
            "moved this issue to `egregore:under-specified`. Address these and re-apply `egregore:triage`"
        } else {
            "left this issue's labels as they are. Address these and re-apply `egregore:triage`"
        };
        self.upsert_feedback_note(iid, &crate::feedback::sent_back(by, action, reasons))
    }

    fn under_specified_status(&self) -> &str {
        EgregoreLabel::UnderSpecified.name()
    }

    fn triage_feedback(&self, id: &IssueId) -> Result<Option<TriageFeedback>> {
        let Some(note) = self.feedback_note(Self::require_gitlab_iid(id)?)? else {
            return Ok(None);
        };
        let Some(verdict) = crate::feedback::read_verdict(&note.body) else {
            return Ok(None);
        };
        // A later verdict edits the note in place.
        let written_at = note.updated_at.as_deref().unwrap_or(&note.created_at);
        let at = crate::http::forge_epoch_secs(&format_args!("note {} on {id}", note.id), written_at)?;
        Ok(Some(TriageFeedback { verdict, at }))
    }

    fn comment_on_issue(&self, id: &IssueId, body: &str) -> Result<()> {
        self.post_note(Self::require_gitlab_iid(id)?, body)
    }

    fn close_as_solved(&self, id: &IssueId, comment: &str) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        self.post_note(iid, comment)?;
        let close = serde_json::json!({ "add_labels": self.labels.duplicate(), "state_event": "close" });
        self.update_issue(iid, &close)
    }

    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition> {
        let iid = Self::require_gitlab_iid(id)?;
        if stage == Stage::InReview {
            return Err(Error::Tracker(format!("GitLab issue {}#{iid} holds no review stage", self.repo)));
        }
        let path = format!("/projects/{}/issues/{iid}", self.encoded_project());
        let raw: GitLabIssue = self.rest_get(&path)?;
        let target_label = stage.label();
        let removed: Vec<&str> = EgregoreLabel::STAGE_LABELS
            .into_iter()
            .filter(|&label| Some(label) != target_label && raw.labels.iter().any(|l| l == label.name()))
            .map(EgregoreLabel::name)
            .collect();
        let removed_owned: Vec<String> = removed.iter().map(|&name| name.to_owned()).collect();
        match target_label {
            Some(label) => {
                self.update_issue_labels(iid, &[label.name()], &removed)?;
                Ok(IssueTransition::Labels { removed: removed_owned, added: vec![label.name().to_owned()] })
            }
            None => {
                let mut payload = serde_json::Map::new();
                payload.insert("state_event".to_owned(), serde_json::Value::String("close".to_owned()));
                if !removed.is_empty() {
                    payload.insert("remove_labels".to_owned(), serde_json::Value::String(removed.join(",")));
                }
                self.update_issue(iid, &serde_json::Value::Object(payload))?;
                Ok(IssueTransition::Labels { removed: removed_owned, added: Vec::new() })
            }
        }
    }

    fn revert_stage(&self, id: &IssueId, to: Stage, note: &str) -> Result<IssueTransition> {
        let iid = Self::require_gitlab_iid(id)?;
        let transition = self.set_stage(id, to)?;
        self.post_note(iid, note)?;
        Ok(transition)
    }

    fn create_issue(&self, draft: &IssueDraft) -> Result<IssueId> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/issues");
        let mut labels = draft.labels.clone();
        if let Some(priority_label) = self.labels.priority(draft.priority) {
            labels.push(priority_label.to_owned());
        }
        if draft.ready_for_triage {
            labels.push(EgregoreLabel::Triage.name().to_owned());
        }
        if let Some(issue_type) = &draft.issue_type {
            labels.push(issue_type.as_str().to_owned());
        }
        let payload = serde_json::json!({
            "title": draft.title,
            "description": draft.body,
            "labels": labels.join(","),
        });
        let created: GitLabIssueIid = self.rest_post(&path, &payload)?;
        Ok(IssueId::GitLab(created.iid))
    }

    fn list_blocking_relations(&self, finished: FinishedIssues) -> Result<Vec<RelatedIssue>> {
        self.blocking_relations(finished)
    }
}

impl GitLabAdapter {
    /// Returns `issue` at `stage`, with its open blockers and, for a ready one, who marked it.
    fn queued_issue(&self, issue: GitLabIssue, stage: Stage) -> Result<QueuedIssue> {
        let priority = self.labels.from_labels(issue.labels.iter().map(String::as_str));
        let issue_type = infer_issue_type(&issue.labels, issue.issue_type.as_deref());
        let open_blockers = self.list_open_blockers(issue.iid)?;
        let (stage_actor, previous_stage) = if stage == Stage::Ready {
            let events = self.issue_label_events(issue.iid)?;
            (gitlab_stage_actor(stage, &events), gitlab_previous_stage(stage, &issue.labels, &events))
        } else {
            (None, None)
        };
        Ok(QueuedIssue {
            repo: self.repo.clone(),
            issue_id: IssueId::GitLab(issue.iid),
            stage,
            title: issue.title,
            priority,
            issue_type,
            labels: issue.labels,
            created_at: issue.created_at,
            branch_hint: None,
            open_blockers,
            stage_actor,
            previous_stage,
            label_actors: Vec::new(),
        })
    }
}

/// Returns the query parameters that select `issues`.
fn iids_query(issues: &BTreeSet<IssueId>) -> Result<String> {
    let of_issue = |id| Ok(format!("iids[]={}", GitLabAdapter::require_gitlab_iid(id)?));
    Ok(issues.iter().map(of_issue).collect::<Result<Vec<_>>>()?.join("&"))
}
