use std::collections::{BTreeMap, BTreeSet};

use egregore_factory_rules::config::TriageOnFail;
use egregore_factory_rules::daemon::{QueuedIssue, Stage};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::issue_status::IssueStatus;
use egregore_factory_rules::labels::EgregoreLabel;
use egregore_factory_rules::ports::{
    ClosedIssue, CommentAuthorKind, FinishedIssues, FoundIssues, IssueComment, IssueDraft, IssueId,
    IssueReadinessState, IssueState, IssueTracker, IssueTransition, RelatedIssue, SentBackBy, TrackedIssue,
    TrackerIssue, TriageFeedback,
};
use egregore_factory_rules::triage::issue_rules::IssueType;

use super::types::*;
use super::*;
use crate::offered_issue::{choices, issue_count};
use crate::updated_issue::{UpdatedIssue, issue_state};
use egregore_contracts::queue::QueueChoices;
use egregore_contracts::time::rfc3339_utc;

/// The fields that [`GraphQlOpenIssue`] reads.
const QUEUED_ISSUE_FIELDS: &str = r"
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
";

const ISSUE_NUMBERS: &str = r"
    query($search: String!, $after: String) {
      search(query: $search, type: ISSUE, first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { ... on Issue { number } }
      }
    }
";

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
            Some(note) => self.upsert_feedback_comment(number, &crate::feedback::ready(note)),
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

        let moved = format!(
            "moved this issue to {} and `egregore:under-specified`. Address these and move the issue back to Todo",
            self.backlog
        );
        let action = if on_fail.moves() {
            moved.as_str()
        } else {
            "left this issue in Todo and added `egregore:under-specified`. Address these and remove the label to have \
             it triaged again"
        };
        self.upsert_feedback_comment(number, &crate::feedback::sent_back(by, action, reasons))
    }

    fn under_specified_status(&self) -> &str {
        &self.backlog
    }

    /// Returns nothing: the daemon triages GitHub issues, so the ledger has the verdict.
    fn triage_feedback(&self, _id: &IssueId) -> Result<Option<TriageFeedback>> {
        Ok(None)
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

    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition> {
        let number = Self::require_github_number(id)?;
        let status = IssueStatus::for_stage(stage).ok_or_else(|| {
            Error::Tracker("GitHub holds no ready status; the daemon triages Todo issues in the queue".to_owned())
        })?;
        match stage {
            Stage::Closed => {
                self.update_issue(number, &serde_json::json!({ "state": "closed" }))?;
                Ok(IssueTransition::State { to: self.status_name(status).to_owned() })
            }
            Stage::UnderSpecified => {
                self.add_labels(number, &[EgregoreLabel::UnderSpecified.name()])?;
                self.set_status(number, status)
            }
            // The label would keep the daemon from judging the issue again.
            Stage::Triage | Stage::InProgress => {
                self.remove_label(number, EgregoreLabel::UnderSpecified.name())?;
                self.set_status(number, status)
            }
            Stage::Ready | Stage::InReview => self.set_status(number, status),
        }
    }

    fn revert_stage(&self, id: &IssueId, to: Stage, note: &str) -> Result<IssueTransition> {
        let number = Self::require_github_number(id)?;
        let transition = self.set_stage(id, to)?;
        self.post_comment(number, note)?;
        Ok(transition)
    }

    fn list_issues_updated_since(&self, since: Option<u64>) -> Result<Vec<TrackedIssue>> {
        let query = r"
            query($owner: String!, $name: String!, $filter: IssueFilters, $after: String) {
              repository(owner: $owner, name: $name) {
                issues(first: 100, after: $after, filterBy: $filter, orderBy: { field: UPDATED_AT, direction: ASC }) {
                  pageInfo { hasNextPage endCursor }
                  nodes { number title state createdAt closedAt updatedAt }
                }
              }
            }
        ";
        let since = since.map(rfc3339_utc).transpose()?;
        let variables = serde_json::json!({
            "owner": self.repo.owner,
            "name": self.repo.name,
            "filter": since.map(|since| serde_json::json!({ "since": since })),
        });
        let nodes = self.graphql_pages(query, variables, |data: GraphQlUpdatedIssuesData| {
            data.repository.map(|repository| repository.issues).ok_or_else(|| self.repository_not_found())
        })?;
        nodes.into_iter().map(|issue: UpdatedIssue| issue.tracked(IssueId::GitHub)).collect()
    }

    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
        let query = format!(
            "query($search: String!, $after: String) {{
              search(query: $search, type: ISSUE, first: 50, after: $after) {{
                pageInfo {{ hasNextPage endCursor }}
                nodes {{ ... on Issue {{ {QUEUED_ISSUE_FIELDS} }} }}
              }}
            }}"
        );
        let mut issues = BTreeMap::new();
        for search in queue::searches(&self.queue, &self.repo, &self.queue_assignees()?, &self.labels, &self.backlog) {
            let variables = serde_json::json!({ "search": search });
            for node in self.graphql_pages(&query, variables, |data: GraphQlOpenIssuesData| Ok(data.search))? {
                if issues.contains_key(&node.number) {
                    continue;
                }
                if let Some(stage) = node.status_stage() {
                    issues.insert(node.number, self.queued_issue(node, stage)?);
                }
            }
        }
        Ok(issues.into_values().collect())
    }

    fn find_issues(&self, issues: &BTreeSet<IssueId>) -> Result<FoundIssues> {
        let query = format!(
            "query($owner: String!, $name: String!, $number: Int!) {{
              repository(owner: $owner, name: $name) {{ issue(number: $number) {{ {QUEUED_ISSUE_FIELDS} }} }}
            }}"
        );
        let mut found = FoundIssues::default();
        // GraphQL answers a number it does not know, or one of a pull request, with an error.
        let open = self.issue_states_among(issues)?.into_iter().filter(|(_, state)| *state == IssueState::Open);
        for (id, _) in open {
            let number = Self::require_github_number(&id)?;
            let variables = serde_json::json!({ "owner": self.repo.owner, "name": self.repo.name, "number": number });
            let data: GraphQlNumberedIssueData = self.graphql(&query, &variables)?;
            let Some(node) = data.repository.and_then(|repository| repository.issue) else {
                continue;
            };
            let stage = node.stage();
            let issue = self.queued_issue(node, stage.unwrap_or(Stage::Triage))?;
            found.push(stage, issue);
        }
        Ok(found)
    }

    fn issues_passing_filter(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeSet<IssueId>> {
        let mut wanted = issues.iter().map(Self::require_github_number).collect::<Result<BTreeSet<u64>>>()?;
        if wanted.is_empty() {
            return Ok(BTreeSet::new());
        }
        let mut passing = BTreeSet::new();
        for search in queue::passing_searches(&self.queue, &self.repo, &self.queue_assignees()?, &self.labels) {
            for number in self.listed_numbers(&search, &wanted)? {
                wanted.remove(&number);
                passing.insert(IssueId::GitHub(number));
            }
        }
        Ok(passing)
    }

    fn count_passing_filter(&self) -> Result<u32> {
        let mut passing = BTreeSet::new();
        for search in queue::counted_searches(&self.queue, &self.repo, &self.queue_assignees()?, &self.labels) {
            let variables = serde_json::json!({ "search": search });
            let found =
                self.graphql_pages(ISSUE_NUMBERS, variables, |data: GraphQlIssueNumbersData| Ok(data.search))?;
            passing.extend(found.into_iter().map(|issue| issue.number));
        }
        issue_count(passing.len())
    }

    /// Lists the issues instead of searching for them, because a search returns at most 1,000.
    fn queue_choices(&self) -> Result<QueueChoices> {
        let query = r"
            query($owner: String!, $name: String!, $after: String) {
              repository(owner: $owner, name: $name) {
                issues(states: OPEN, first: 100, after: $after) {
                  pageInfo { hasNextPage endCursor }
                  nodes { labels(first: 50) { nodes { name } } author { __typename login } }
                }
              }
            }
        ";
        let variables = serde_json::json!({ "owner": self.repo.owner, "name": self.repo.name });
        let issues = self.graphql_pages(query, variables, |data: GraphQlOfferedIssuesData| {
            data.repository.map(|repository| repository.issues).ok_or_else(|| self.repository_not_found())
        })?;
        let statuses = IssueStatus::ALL.into_iter().filter(|status| *status != IssueStatus::Done);
        choices(
            issues.into_iter().map(GraphQlOfferedIssue::offered),
            statuses.map(|status| self.status_name(status).to_owned()).collect(),
        )
    }

    fn issue_states_among(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeMap<IssueId, IssueState>> {
        let mut states = BTreeMap::new();
        for id in issues {
            let number = Self::require_github_number(id)?;
            let path = format!("{}/issues/{number}", self.repo_path());
            // Read one issue at a time: a GraphQL query for several fails when GitHub does not know one of them.
            let issue: Option<RestIssueState> = self.rest_get_optional(&path)?;
            // GitHub redirects the number of a transferred issue to the issue in its new repository.
            let is_asked = |issue: &RestIssueState| issue.pull_request.is_none() && issue.number == number;
            if let Some(issue) = issue.filter(is_asked) {
                states.insert(id.clone(), issue_state(&issue.state));
            }
        }
        Ok(states)
    }

    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition> {
        self.set_stage(id, Stage::InProgress)
    }

    fn return_to_backlog(&self, id: &IssueId) -> Result<IssueTransition> {
        self.set_status(Self::require_github_number(id)?, IssueStatus::Backlog)
    }

    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>> {
        // Closing an issue sets its status to Done, so nothing is left to release.
        Ok(Vec::new())
    }

    fn release_issue(&self, id: &IssueId, _labels: &[String]) -> Result<()> {
        Err(Error::Tracker(format!("GitHub issue {id} needs no release: closing it sets its status")))
    }

    fn create_issue(&self, draft: &IssueDraft) -> Result<IssueId> {
        let path = format!("{}/issues", self.repo_path());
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

impl GitHubAdapter {
    /// Returns the numbers in `wanted` that `search` lists. Search has no qualifier for an issue number, so this reads
    /// pages until it has found each one or the results end.
    fn listed_numbers(&self, search: &str, wanted: &BTreeSet<u64>) -> Result<BTreeSet<u64>> {
        let mut found = BTreeSet::new();
        let mut after: Option<String> = None;
        while found.len() < wanted.len() {
            let variables = serde_json::json!({ "search": search, "after": after });
            let GraphQlIssueNumbersData { search: page } = self.graphql(ISSUE_NUMBERS, &variables)?;
            found.extend(page.nodes.into_iter().map(|issue| issue.number).filter(|number| wanted.contains(number)));
            if !page.page_info.has_next_page {
                break;
            }
            after = page.page_info.end_cursor;
        }
        Ok(found)
    }
}

/// Returns whether issue triage may judge an issue with `status`: only an issue offered in Todo.
pub(super) fn readiness_state(status: Option<&str>) -> IssueReadinessState {
    match status {
        Some(name) if IssueStatus::from_name(name) == Some(IssueStatus::Todo) => IssueReadinessState::ReadyForTriage,
        Some(name) => IssueReadinessState::OutsideTriageStage(format!("has status `{name}`, not `Todo`")),
        None => IssueReadinessState::OutsideTriageStage("has no status, not `Todo`".to_owned()),
    }
}
