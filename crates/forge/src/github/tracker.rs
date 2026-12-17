use std::collections::BTreeMap;

use egregore_domain::config::TriageOnFail;
use egregore_domain::daemon::{QueuedIssue, Stage};
use egregore_domain::error::{Error, Result};
use egregore_domain::issue_status::IssueStatus;
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{
    ClosedIssue, CommentAuthorKind, FinishedIssues, IssueComment, IssueDraft, IssueId, IssueReadinessState,
    IssueTracker, IssueTransition, RelatedIssue, SentBackBy, TrackerIssue,
};
use egregore_domain::spec::{Collapsible, with_spec};
use egregore_domain::triage::issue_rules::IssueType;

use super::types::*;
use super::*;

impl IssueTracker for GitHubAdapter {
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue> {
        let number = Self::require_github_number(id)?;
        let query = r"
            query($owner: String!, $name: String!, $number: Int!) {
              repository(owner: $owner, name: $name) {
                issue(number: $number) {
                  number
                  title
                  body
                  issueType { name }
                  status { name }
                  labels(first: 50) { nodes { name } }
                  blockedBy(first: 50) { nodes { number state repository { nameWithOwner } } }
                  comments(first: 100) {
                    nodes {
                      body
                      createdAt
                      author {
                        __typename
                        login
                      }
                    }
                  }
                }
              }
            }
        ";
        let variables = serde_json::json!({
            "owner": self.repo.owner,
            "name": self.repo.name,
            "number": number,
        });
        let data: GraphQlIssueData = self.graphql(query, &variables)?;
        let raw = data
            .repository
            .and_then(|r| r.issue)
            .ok_or_else(|| Error::Tracker(format!("issue {}#{number} was not found", self.repo)))?;

        let labels: Vec<String> = raw.labels.nodes.into_iter().map(|l| l.name).collect();
        let readiness_state = readiness_state(raw.status.as_ref().map(|status| status.name.as_str()));

        let comments = raw
            .comments
            .nodes
            .into_iter()
            .map(|c| {
                let (author, author_kind) = match c.author {
                    Some(actor) => {
                        let kind = if actor.typename.as_deref() == Some("Bot") {
                            CommentAuthorKind::Bot
                        } else {
                            CommentAuthorKind::Human
                        };
                        (actor.login, kind)
                    }
                    None => ("ghost".to_owned(), CommentAuthorKind::Bot),
                };
                IssueComment { author, body: c.body, created_at: c.created_at, author_kind }
            })
            .collect();

        let open_blockers = self.open_blocker_names(raw.blocked_by);

        Ok(TrackerIssue {
            id: IssueId::GitHub(raw.number),
            title: raw.title,
            body: raw.body,
            readiness_state,
            labels,
            issue_type: raw.issue_type.map(|t| IssueType::from_name(&t.name)),
            comments,
            open_blockers,
        })
    }

    /// Leaves the issue in Todo, since the daemon claims an issue that passes triage in the same pass.
    fn mark_ready(&self, id: &IssueId, note: Option<&str>) -> Result<()> {
        let number = Self::require_github_number(id)?;
        self.remove_label(number, EgregoreLabel::UnderSpecified.name())?;
        match note {
            Some(note) => self.upsert_feedback_comment(number, &format!("{FEEDBACK_MARKER}\n{note}")),
            None => Ok(()),
        }
    }

    fn mark_not_ready(&self, id: &IssueId, by: SentBackBy, reasons: &[String], on_fail: TriageOnFail) -> Result<()> {
        let number = Self::require_github_number(id)?;
        if on_fail.moves() {
            self.set_stage(id, Stage::UnderSpecified)?;
        } else if !on_fail.is_silent() {
            self.add_labels(number, &[EgregoreLabel::UnderSpecified.name()])?;
        }
        if !on_fail.comments() {
            return Ok(());
        }

        let mut body = String::from(FEEDBACK_MARKER);
        body.push_str(&format!(
            "\n{} {}",
            by.name(),
            if on_fail.moves() {
                "moved this issue to Backlog and `egregore:under-specified`. Address these and move the issue back \
                 to Todo:\n"
            } else {
                "left this issue in Todo and added `egregore:under-specified`. Address these and remove the label \
                 to have it triaged again:\n"
            }
        ));
        for reason in reasons {
            body.push_str("\n- ");
            body.push_str(reason);
        }
        self.upsert_feedback_comment(number, &body)
    }

    fn comment_on_issue(&self, id: &IssueId, body: &str) -> Result<()> {
        self.post_comment(Self::require_github_number(id)?, body)
    }

    fn close_as_solved(&self, id: &IssueId, comment: &str) -> Result<()> {
        let number = Self::require_github_number(id)?;
        self.post_comment(number, comment)?;
        self.add_labels(number, &[self.labels.duplicate()])?;
        self.update_issue(number, &serde_json::json!({ "state": "closed", "state_reason": "completed" }))
    }

    fn write_spec(&self, id: &IssueId, spec: &str) -> Result<()> {
        let number = Self::require_github_number(id)?;
        let current: RestIssueBody = self.rest_json("GET", &self.issue_path(number), Option::<&()>::None)?;
        let body = with_spec(current.body.as_deref().unwrap_or_default(), spec, Collapsible::Details);
        self.update_issue(number, &serde_json::json!({ "body": body }))
    }

    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition> {
        let number = Self::require_github_number(id)?;
        let status = IssueStatus::for_stage(stage).ok_or_else(|| {
            Error::Tracker("GitHub holds no ready status; the daemon triages Todo issues at pickup".to_owned())
        })?;
        match stage {
            Stage::Closed => {
                self.update_issue(number, &serde_json::json!({ "state": "closed" }))?;
                Ok(IssueTransition::State { to: status.name().to_owned() })
            }
            Stage::UnderSpecified => {
                self.add_labels(number, &[EgregoreLabel::UnderSpecified.name()])?;
                self.set_status(number, status)
            }
            Stage::Ready | Stage::Triage | Stage::InProgress | Stage::InReview => self.set_status(number, status),
        }
    }

    fn revert_stage(&self, id: &IssueId, to: Stage, note: &str) -> Result<IssueTransition> {
        let number = Self::require_github_number(id)?;
        let transition = self.set_stage(id, to)?;
        self.post_comment(number, note)?;
        Ok(transition)
    }

    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
        let query = r"
            query($search: String!) {
              search(query: $search, type: ISSUE, first: 100) {
                nodes {
                  ... on Issue {
                    number
                    title
                    createdAt
                    issueType { name }
                    status { name }
                    labels(first: 20) { nodes { name } }
                    blockedBy(first: 20) { nodes { number state repository { nameWithOwner } } }
                    labeled: timelineItems(itemTypes: [LABELED_EVENT], last: 100) {
                      nodes { ... on LabeledEvent { createdAt label { name } actor { __typename login } } }
                    }
                    unlabeled: timelineItems(itemTypes: [UNLABELED_EVENT], last: 100) {
                      nodes { ... on UnlabeledEvent { createdAt label { name } actor { __typename login } } }
                    }
                  }
                }
              }
            }
        ";
        let mut issues = BTreeMap::new();
        for search in pickup::searches(&self.pickup, &self.repo, &self.pickup_assignees()?, &self.labels) {
            let data: GraphQlOpenIssuesData = self.graphql(query, &serde_json::json!({ "search": search }))?;
            for node in data.search.nodes {
                if issues.contains_key(&node.number) {
                    continue;
                }
                if let Some(issue) = self.queued_issue(node)?
                    && let IssueId::GitHub(number) = issue.issue_id
                {
                    issues.entry(number).or_insert(issue);
                }
            }
        }
        Ok(issues.into_values().collect())
    }

    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition> {
        self.set_stage(id, Stage::InProgress)
    }

    fn drop_claim(&self, id: &IssueId, note: &str) -> Result<()> {
        let number = Self::require_github_number(id)?;
        self.set_status(number, IssueStatus::Backlog)?;
        self.post_comment(number, note)
    }

    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>> {
        // Closing an issue sets its status to Done, so nothing is left to release.
        Ok(Vec::new())
    }

    fn release_issue(&self, id: &IssueId, _labels: &[String]) -> Result<()> {
        Err(Error::Tracker(format!("GitHub issue {id} needs no release: closing it sets its status")))
    }

    fn create_issue(&self, draft: &IssueDraft) -> Result<IssueId> {
        let path = format!("/repos/{}/{}/issues", self.repo.owner, self.repo.name);
        let mut labels = draft.labels.clone();
        if let Some(priority_label) = self.labels.priority(draft.priority) {
            labels.push(priority_label.to_owned());
        }
        let mut payload = serde_json::json!({
            "title": draft.title,
            "body": draft.body,
            "labels": labels,
        });
        if let Some(issue_type) = &draft.issue_type
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("type".to_owned(), serde_json::Value::String(issue_type.as_str().to_owned()));
        }
        let created: RestCreatedIssue = self.rest_json("POST", &path, Some(&payload))?;
        if draft.ready_for_triage {
            self.set_status_of_node(&created.node_id, IssueStatus::Todo)?;
        }
        Ok(IssueId::GitHub(created.number))
    }

    fn list_blocking_relations(&self, finished: FinishedIssues) -> Result<Vec<RelatedIssue>> {
        self.blocking_relations(finished)
    }
}

/// Returns whether issue triage may judge an issue with `status`: only an issue offered in Todo.
pub(super) fn readiness_state(status: Option<&str>) -> IssueReadinessState {
    match status {
        Some(name) if IssueStatus::from_name(name) == Some(IssueStatus::Todo) => IssueReadinessState::ReadyForTriage,
        Some(name) => IssueReadinessState::Other(format!("has status `{name}`, not `Todo`")),
        None => IssueReadinessState::Other("has no status, not `Todo`".to_owned()),
    }
}
