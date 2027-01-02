//! GitHub's native issue status: the repository's status ids, and moving an issue between statuses.

use serde::Deserialize;

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::issue_status::IssueStatus;
use egregore_factory_rules::ports::IssueTransition;

use super::{GitHubAdapter, Nodes};

const SET_ISSUE_STATUS: &str = r"
    mutation($issueId: ID!, $statusId: ID!) {
      setIssueStatus(input: { issueId: $issueId, statusId: $statusId }) { clientMutationId }
    }
";

/// Status an issue can take in one repository. GitHub numbers statuses per repository.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct PlanningStatus {
    id: String,
    name: String,
}

impl GitHubAdapter {
    /// Returns the names of the statuses the repository's issues can take, as GitHub lists them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] if the statuses cannot be read.
    pub fn issue_statuses(&self) -> Result<Vec<String>> {
        Ok(self.planning_statuses()?.iter().map(|status| status.name.clone()).collect())
    }

    /// Moves issue `number` to `status` and returns the change.
    pub(super) fn set_status(&self, number: u64, status: IssueStatus) -> Result<IssueTransition> {
        let issue_id = self.issue_node_id(number)?;
        self.set_status_of_node(&issue_id, status)
    }

    /// Moves the issue whose GraphQL node id is `issue_id` to `status` and returns the change.
    pub(super) fn set_status_of_node(&self, issue_id: &str, status: IssueStatus) -> Result<IssueTransition> {
        let variables = serde_json::json!({ "issueId": issue_id, "statusId": self.status_id(status)? });
        let _: serde_json::Value = self.graphql(SET_ISSUE_STATUS, &variables)?;
        Ok(IssueTransition::State { to: self.status_name(status).to_owned() })
    }

    /// Returns the name of `status` in this repository, whose maintainer may name another status as the backlog.
    pub(super) fn status_name(&self, status: IssueStatus) -> &str {
        if status == IssueStatus::Backlog { &self.backlog } else { status.name() }
    }

    fn status_id(&self, status: IssueStatus) -> Result<String> {
        self.planning_statuses()?
            .iter()
            .find(|candidate| candidate.name.eq_ignore_ascii_case(self.status_name(status)))
            .map(|found| found.id.clone())
            .ok_or_else(|| Error::Tracker(format!("{} has no `{}` issue status", self.repo, self.status_name(status))))
    }

    /// Reads the repository's statuses once per adapter, since their ids do not change while the daemon runs.
    fn planning_statuses(&self) -> Result<&[PlanningStatus]> {
        if let Some(cached) = self.statuses.get() {
            return Ok(cached);
        }
        let query = r"
            query($owner: String!, $name: String!) {
              repository(owner: $owner, name: $name) { planningStatuses(first: 20) { nodes { id name } } }
            }
        ";
        let variables = serde_json::json!({ "owner": self.repo.owner, "name": self.repo.name });
        let data: StatusesData = self.graphql(query, &variables)?;
        let repository = data.repository.ok_or_else(|| Error::Tracker(format!("{} was not found", self.repo)))?;
        Ok(self.statuses.get_or_init(|| repository.planning_statuses.nodes))
    }

    fn issue_node_id(&self, number: u64) -> Result<String> {
        let query = r"
            query($owner: String!, $name: String!, $number: Int!) {
              repository(owner: $owner, name: $name) { issue(number: $number) { id } }
            }
        ";
        let variables = serde_json::json!({ "owner": self.repo.owner, "name": self.repo.name, "number": number });
        let data: IssueIdData = self.graphql(query, &variables)?;
        data.repository
            .and_then(|repository| repository.issue)
            .map(|issue| issue.id)
            .ok_or_else(|| Error::Tracker(format!("issue {}#{number} was not found", self.repo)))
    }
}

#[derive(Debug, Deserialize)]
struct StatusesData {
    repository: Option<StatusesRepository>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusesRepository {
    planning_statuses: Nodes<PlanningStatus>,
}

#[derive(Debug, Deserialize)]
struct IssueIdData {
    repository: Option<IssueIdRepository>,
}

#[derive(Debug, Deserialize)]
struct IssueIdRepository {
    issue: Option<NodeId>,
}

#[derive(Debug, Deserialize)]
struct NodeId {
    id: String,
}
