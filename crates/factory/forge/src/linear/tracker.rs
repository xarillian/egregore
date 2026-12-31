use std::collections::{BTreeMap, BTreeSet};

use egregore_factory_rules::config::TriageOnFail;
use egregore_factory_rules::daemon::{QueuedIssue, Stage};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::EgregoreLabel;
use egregore_factory_rules::ports::{
    ClosedIssue, CommentAuthorKind, FinishedIssues, FoundIssues, IssueComment, IssueDraft, IssueId,
    IssueReadinessState, IssueState, IssueTracker, IssueTransition, RelatedIssue, RepoId, SentBackBy, TrackedIssue,
    TrackerIssue, TriageFeedback,
};
use egregore_factory_rules::triage::issue_rules::IssueType;

use super::types::*;
use super::*;
use crate::offered_issue::{choices, issue_count};
use egregore_contracts::pickup::PickupChoices;

impl IssueTracker for LinearAdapter {
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;

        let readiness_state = if raw.state.name == self.states.triage {
            IssueReadinessState::ReadyForTriage
        } else {
            IssueReadinessState::OutsideTriageStage(format!("is in {}, not {}", raw.state.name, self.states.triage))
        };

        let labels: Vec<String> = raw.labels.nodes.into_iter().map(|l| l.name).collect();
        let issue_type = if labels.iter().any(|l| l.eq_ignore_ascii_case("Decision")) {
            Some(IssueType::Decision)
        } else if labels.iter().any(|l| l.eq_ignore_ascii_case("Research")) {
            Some(IssueType::Research)
        } else {
            None
        };

        let comments = raw
            .comments
            .nodes
            .into_iter()
            .map(|c| {
                let (author, author_kind) = match c.user {
                    Some(user) => {
                        let kind =
                            if user.app == Some(true) { CommentAuthorKind::Bot } else { CommentAuthorKind::Human };
                        (user.name, kind)
                    }
                    None => ("app".to_owned(), CommentAuthorKind::Bot),
                };
                IssueComment { author, body: c.body, created_at: c.created_at, author_kind }
            })
            .collect();

        let open_blockers = raw
            .inverse_relations
            .nodes
            .into_iter()
            .filter(|rel| rel.kind == "blocks" && rel.issue.state.kind != "completed")
            .map(|rel| rel.issue.identifier)
            .collect();

        Ok(TrackerIssue {
            id: IssueId::Linear(raw.identifier),
            title: raw.title,
            body: raw.description,
            readiness_state,
            labels,
            issue_type,
            comments,
            open_blockers,
        })
    }

    fn mark_ready(&self, id: &IssueId, note: Option<&str>) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let assignee = self.assignee_on_ready(&raw)?;
        self.update_issue(&raw, &self.states.ready, assignee.as_deref())?;
        match note {
            Some(note) => self.create_comment(&raw, note),
            None => Ok(()),
        }
    }

    fn mark_not_ready(&self, id: &IssueId, by: SentBackBy, reasons: &[String], on_fail: TriageOnFail) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        if on_fail.moves() {
            self.move_to_state(&raw, &self.states.not_ready)?;
        }
        if !on_fail.comments() {
            return Ok(());
        }

        let action = if on_fail.moves() {
            format!("moved this issue back to {}. It is not ready for an agent", self.states.not_ready)
        } else {
            format!("left this issue in {}. It is not ready for an agent", raw.state.name)
        };
        let mut body = crate::feedback::sent_back_text(by, &action, reasons);
        body.push_str(&format!("\n\nFix these and move the issue to {} again.", self.states.triage));
        self.create_comment(&raw, &body)
    }

    fn under_specified_status(&self) -> &str {
        &self.states.not_ready
    }

    fn triage_feedback(&self, id: &IssueId) -> Result<Option<TriageFeedback>> {
        // Linear keeps each verdict as a comment of its own.
        let raw = self.fetch_raw_issue(Self::require_identifier(id)?)?;
        let mut newest: Option<TriageFeedback> = None;
        for comment in raw.comments.nodes.into_iter().filter(RawLinearComment::is_own) {
            let Some(verdict) = crate::feedback::read_verdict(&comment.body) else {
                continue;
            };
            let at = crate::http::forge_epoch_secs(&format_args!("a comment on {id}"), &comment.created_at)?;
            if newest.as_ref().is_none_or(|newest| newest.at < at) {
                newest = Some(TriageFeedback { verdict, at });
            }
        }
        Ok(newest)
    }

    fn comment_on_issue(&self, id: &IssueId, body: &str) -> Result<()> {
        let raw = self.fetch_raw_issue(Self::require_identifier(id)?)?;
        self.create_comment(&raw, body)
    }

    fn close_as_solved(&self, id: &IssueId, comment: &str) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let completed = Self::completed_state(&raw)?;
        let spec = EgregoreLabel::Duplicate.spec_with(&self.labels);
        let label = self.team_label_id(&raw, &spec)?;
        self.create_comment(&raw, comment)?;
        let mut input = serde_json::Map::new();
        input.insert("stateId".to_owned(), completed.into());
        // Send `addedLabelIds`, not `labelIds`, which would drop the issue's other labels.
        input.insert("addedLabelIds".to_owned(), serde_json::json!([label]));
        self.send_issue_update(&raw, &input, &format!("closing {} as already solved", raw.identifier))
    }

    fn issues_passing_pickup(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeSet<IssueId>> {
        let numbers = issues.iter().map(issue_number).collect::<Result<Vec<u64>>>()?;
        if numbers.is_empty() {
            return Ok(BTreeSet::new());
        }
        let (team_key, project_id) = (self.listed_team()?, self.pickup_project_id()?);
        let maintainer = self.maintainer.as_deref();
        let filter =
            pickup::passing_issues_filter(&self.pickup, team_key, &numbers, maintainer, project_id.as_deref())?;
        let Some(filter) = filter else {
            return Ok(BTreeSet::new());
        };
        self.issues_among(issues, &filter)
    }

    fn count_passing_pickup(&self) -> Result<u32> {
        let query = r"
            query($filter: IssueFilter!, $after: String) {
              issues(first: 100, after: $after, filter: $filter) {
                pageInfo { hasNextPage endCursor }
                nodes { identifier }
              }
            }
        ";
        let (team_key, project_id) = (self.listed_team()?, self.pickup_project_id()?);
        let maintainer = self.maintainer.as_deref();
        let filter = pickup::counted_issues_filter(&self.pickup, team_key, maintainer, project_id.as_deref())?;
        let Some(filter) = filter else {
            return Ok(0);
        };
        let passing: Vec<IdentifierNode> = self.issue_pages(query, &filter)?;
        issue_count(passing.len())
    }

    fn pickup_choices(&self) -> Result<PickupChoices> {
        let query = r"
            query($filter: IssueFilter!, $after: String) {
              issues(first: 100, after: $after, filter: $filter) {
                pageInfo { hasNextPage endCursor }
                nodes { labels { nodes { name } } creator { displayName } }
              }
            }
        ";
        let team_key = self.listed_team()?;
        let issues: Vec<OfferedLinearIssue> = self.issue_pages(query, &pickup::team_issues_filter(team_key))?;
        let states = self.team(team_key)?.states.nodes.into_iter();
        let open = states.filter(|state| !super::relations::CLOSED_TYPES.contains(&state.kind.as_str()));
        choices(issues.into_iter().map(OfferedLinearIssue::offered), open.map(|state| state.name).collect())
    }

    fn issue_states_among(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeMap<IssueId, IssueState>> {
        // An identifier the operator mistyped can end in a number too large for any issue.
        let numbers: Vec<u64> = issues.iter().filter_map(|issue| issue_number(issue).ok()).collect();
        if numbers.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut states = self.issue_states(&pickup::numbered_issues_filter(self.listed_team()?, &numbers))?;
        // Another team's issue may share a number with one of this team's.
        states.retain(|id, _| issues.contains(id));
        Ok(states)
    }

    fn list_issues_updated_since(&self, since: Option<u64>) -> Result<Vec<TrackedIssue>> {
        self.issues_updated_since(since)
    }

    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
        let filter = self.open_issues_filter(self.listed_team()?)?;
        let staged = |node: OpenLinearIssueNode| {
            let stage = self.stage_for_state(&node.state.name)?;
            Some(self.queued_issue(node, stage))
        };
        self.issues_matching(&filter)?.into_iter().filter_map(staged).collect()
    }

    fn find_issues(&self, issues: &BTreeSet<IssueId>) -> Result<FoundIssues> {
        let numbers = issues.iter().map(issue_number).collect::<Result<Vec<u64>>>()?;
        let mut found = FoundIssues::default();
        if numbers.is_empty() {
            return Ok(found);
        }
        for node in self.issues_matching(&pickup::open_numbered_issues_filter(self.listed_team()?, &numbers))? {
            // Another team's issue may share a number with one of this team's.
            if issues.contains(&IssueId::Linear(node.identifier.clone())) {
                let stage = self.stage_for_state(&node.state.name);
                found.push(stage, self.queued_issue(node, stage.unwrap_or(Stage::Triage))?);
            }
        }
        Ok(found)
    }

    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let assignee = self.assignee_on_claim(&raw)?;
        self.update_issue(&raw, &self.states.claimed, assignee.as_deref())?;
        Ok(IssueTransition::State { to: self.states.claimed.clone() })
    }

    fn drop_claim(&self, id: &IssueId, note: &str) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        self.move_to_state(&raw, &self.states.not_ready)?;
        self.create_comment(&raw, note)
    }

    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let target_name = self.state_name_for_stage(stage)?;
        if raw.team.states.nodes.iter().any(|state| state.name == target_name) {
            self.move_to_state(&raw, target_name)?;
            return Ok(IssueTransition::State { to: target_name.to_owned() });
        }
        if stage == Stage::Closed {
            let completed_id = Self::completed_state(&raw)?;
            let completed_name = raw
                .team
                .states
                .nodes
                .iter()
                .find(|s| s.id == completed_id)
                .map_or_else(|| self.states.closed.clone(), |s| s.name.clone());
            let mut input = serde_json::Map::new();
            input.insert("stateId".to_owned(), completed_id.into());
            self.send_issue_update(&raw, &input, &format!("moving {} to `{completed_name}`", raw.identifier))?;
            return Ok(IssueTransition::State { to: completed_name });
        }
        self.move_to_state(&raw, target_name)?;
        Ok(IssueTransition::State { to: target_name.to_owned() })
    }

    fn revert_stage(&self, id: &IssueId, to: Stage, note: &str) -> Result<IssueTransition> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let target_name = self.state_name_for_stage(to)?;
        self.move_to_state(&raw, target_name)?;
        self.create_comment(&raw, note)?;
        Ok(IssueTransition::State { to: target_name.to_owned() })
    }

    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>> {
        // Linear issues track stages via workflow state, which closing the issue replaces.
        Ok(Vec::new())
    }

    fn release_issue(&self, id: &IssueId, _labels: &[String]) -> Result<()> {
        Err(Error::Tracker(format!("Linear issue {id} has no stage labels to release")))
    }

    fn create_issue(&self, draft: &IssueDraft) -> Result<IssueId> {
        let team_key = self
            .team_key
            .as_deref()
            .ok_or_else(|| Error::Tracker("tracker.team_key is required to create Linear issues".to_owned()))?;
        let team = self.team(team_key)?;

        let state_id = if draft.ready_for_triage { None } else { Some(self.unqueued_state_id(&team)?) };
        let project_id = self.project.as_deref().map(|name| self.project_id(name)).transpose()?;
        // Linear's 0 means no priority.
        let priority = pickup::linear_priority(draft.priority).unwrap_or(0);
        let mutation = r"
            mutation($teamId: String!, $title: String!, $description: String!, $priority: Int!, $projectId: String, $stateId: String) {
              issueCreate(input: {teamId: $teamId, title: $title, description: $description, priority: $priority, projectId: $projectId, stateId: $stateId}) {
                success
                issue { identifier }
              }
            }
        ";
        let data: IssueCreateData = self.graphql(
            mutation,
            &serde_json::json!({
                "teamId": team.id,
                "title": draft.title,
                "description": draft.body,
                "priority": priority,
                "projectId": project_id,
                "stateId": state_id,
            }),
        )?;
        if !data.issue_create.success {
            return Err(Error::Tracker("Linear refused creating issue".to_owned()));
        }
        let ident = data
            .issue_create
            .issue
            .map(|i| i.identifier)
            .ok_or_else(|| Error::Tracker("Linear issueCreate returned no identifier".to_owned()))?;
        Ok(IssueId::Linear(ident))
    }

    fn list_blocking_relations(&self, finished: FinishedIssues) -> Result<Vec<RelatedIssue>> {
        self.blocking_relations(finished)
    }
}

impl LinearAdapter {
    fn listed_team(&self) -> Result<&str> {
        self.team_key
            .as_deref()
            .ok_or_else(|| Error::Tracker("tracker.team_key is required to list open Linear issues".to_owned()))
    }

    fn issues_matching(&self, filter: &serde_json::Value) -> Result<Vec<OpenLinearIssueNode>> {
        let query = r"
            query($filter: IssueFilter!) {
              issues(first: 100, filter: $filter) {
                nodes {
                  identifier
                  title
                  priority
                  createdAt
                  branchName
                  state { name }
                  labels { nodes { name } }
                  inverseRelations { nodes { type issue { identifier state { type } } } }
                  history(last: 25) {
                    nodes {
                      createdAt
                      fromState { name }
                      toState { name }
                      actor { id name displayName email app }
                      botActor { name type subType }
                    }
                  }
                }
              }
            }
        ";
        let data: OpenLinearIssuesData = self.graphql(query, &serde_json::json!({ "filter": filter }))?;
        Ok(data.issues.nodes)
    }

    /// Returns the issue `node` describes at `stage`.
    fn queued_issue(&self, node: OpenLinearIssueNode, stage: Stage) -> Result<QueuedIssue> {
        let (stage_actor, previous_stage) = self.stage_transition_from_history(&node.state.name, &node.history.nodes);
        let blocking = |rel: &RawInverseRelation| rel.kind == "blocks" && rel.issue.state.kind != "completed";
        let blockers = node.inverse_relations.nodes.into_iter().filter(blocking);
        Ok(QueuedIssue {
            repo: RepoId::parse("linear/workspace")?,
            issue_id: IssueId::Linear(node.identifier),
            stage,
            title: node.title,
            priority: pickup::priority_from_linear(node.priority),
            issue_type: None,
            labels: node.labels.nodes.into_iter().map(|label| label.name).collect(),
            created_at: node.created_at,
            branch_hint: Some(node.branch_name),
            open_blockers: blockers.map(|rel| rel.issue.identifier).collect(),
            stage_actor,
            previous_stage,
            label_actors: Vec::new(),
        })
    }

    /// Returns those of `issues` that match `filter`.
    fn issues_among(&self, issues: &BTreeSet<IssueId>, filter: &serde_json::Value) -> Result<BTreeSet<IssueId>> {
        let query = r"
            query($filter: IssueFilter!) {
              issues(first: 100, filter: $filter) { nodes { identifier } }
            }
        ";
        let data: LinearIdentifiersData = self.graphql(query, &serde_json::json!({ "filter": filter }))?;
        let listed = data.issues.nodes.into_iter().map(|node| IssueId::Linear(node.identifier));
        // Another team's issue may share a number with one of this team's.
        Ok(listed.filter(|id| issues.contains(id)).collect())
    }
}

/// Returns the number in an identifier such as `OPS-12`.
fn issue_number(id: &IssueId) -> Result<u64> {
    let identifier = LinearAdapter::require_identifier(id)?;
    let number = identifier.rsplit_once('-').and_then(|(_, number)| number.parse().ok());
    number.ok_or_else(|| Error::Tracker(format!("Linear identifier `{identifier}` ends in no issue number")))
}
