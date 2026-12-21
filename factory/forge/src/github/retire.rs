//! Moves a GitHub repository off the stage labels it no longer uses: each open issue's stage label becomes its status,
//! and the labels are deleted.

use serde::Deserialize;

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::issue_status::IssueStatus;
use egregore_factory_rules::labels::EgregoreLabel;
use egregore_factory_rules::ports::{CodeForge, Stage};

use super::{GitHubAdapter, NamedNode, Nodes};

/// Label that marked a pending decision before the ledger alone held them.
const AWAITING_DECISION: &str = "egregore:awaiting-decision";

/// What [`GitHubAdapter::retire_stage_labels`] changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetireReport {
    /// Open issues moved to a status, by number.
    pub moved: Vec<(u64, IssueStatus)>,
    pub deleted_labels: Vec<String>,
}

impl GitHubAdapter {
    /// Moves each open issue carrying a retired stage label to the status that label stood for, then deletes the
    /// retired labels. Once the labels are gone it only reads.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] if the repository cannot be found, and [`Error::Forge`] or [`Error::Http`] if an issue,
    /// status, or label cannot be read or written.
    pub fn retire_stage_labels(&self) -> Result<RetireReport> {
        let mut report = RetireReport::default();
        for issue in self.open_issues_with_retired_labels()? {
            let labels: Vec<String> = issue.labels.nodes.into_iter().map(|label| label.name).collect();
            let current = issue.status.and_then(|status| IssueStatus::from_name(&status.name));
            if let Some(status) = retirement_status(&labels, current) {
                self.set_status_of_node(&issue.id, status)?;
                report.moved.push((issue.number, status));
            }
        }
        let present: Vec<String> = self.list_labels()?.into_iter().map(|label| label.name).collect();
        for label in retired_label_names().filter(|name| present.iter().any(|seen| seen == name)) {
            let path = format!("{}/labels/{}", self.repo_path(), crate::http::encode_path_segment(label));
            if self.delete_if_present(&path)? {
                report.deleted_labels.push(label.to_owned());
            }
        }
        Ok(report)
    }

    fn open_issues_with_retired_labels(&self) -> Result<Vec<RetiringIssue>> {
        let query = r"
            query($owner: String!, $name: String!, $labels: [String!], $after: String) {
              repository(owner: $owner, name: $name) {
                issues(first: 100, after: $after, states: OPEN, labels: $labels) {
                  pageInfo { hasNextPage endCursor }
                  nodes { id number labels(first: 20) { nodes { name } } status { name } }
                }
              }
            }
        ";
        let labels: Vec<&str> = EgregoreLabel::RETIRED_ON_GITHUB.iter().map(|label| label.name()).collect();
        let mut issues = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let variables = serde_json::json!({ "owner": self.repo.owner, "name": self.repo.name, "labels": labels, "after": after });
            let data: RetiringData = self.graphql(query, &variables)?;
            let page = data.repository.ok_or_else(|| Error::Tracker(format!("{} was not found", self.repo)))?.issues;
            issues.extend(page.nodes);
            match page.page_info.end_cursor.filter(|_| page.page_info.has_next_page) {
                Some(cursor) => after = Some(cursor),
                None => return Ok(issues),
            }
        }
    }
}

fn retired_label_names() -> impl Iterator<Item = &'static str> {
    EgregoreLabel::RETIRED_ON_GITHUB.into_iter().map(EgregoreLabel::name).chain([AWAITING_DECISION])
}

/// Returns the status an issue carrying `labels` moves to from `current`, or `None` when its status already holds
/// that stage or a later one.
fn retirement_status(labels: &[String], current: Option<IssueStatus>) -> Option<IssueStatus> {
    let carries = |label: EgregoreLabel| labels.iter().any(|name| name == label.name());
    if carries(EgregoreLabel::InProgress) {
        let claimed = current.and_then(IssueStatus::stage).is_some_and(Stage::is_claimed);
        return (!claimed).then_some(IssueStatus::InProgress);
    }
    let offered = carries(EgregoreLabel::Implementation) || carries(EgregoreLabel::Triage);
    (offered && matches!(current, None | Some(IssueStatus::Backlog))).then_some(IssueStatus::Todo)
}

#[derive(Debug, Deserialize)]
struct RetiringData {
    repository: Option<RetiringRepository>,
}

#[derive(Debug, Deserialize)]
struct RetiringRepository {
    issues: RetiringPage,
}

#[derive(Debug, Deserialize)]
struct RetiringPage {
    #[serde(rename = "pageInfo")]
    page_info: PageInfo,
    nodes: Vec<RetiringIssue>,
}

#[derive(Debug, Deserialize)]
struct PageInfo {
    #[serde(rename = "hasNextPage")]
    has_next_page: bool,
    #[serde(rename = "endCursor")]
    end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RetiringIssue {
    id: String,
    number: u64,
    labels: Nodes<NamedNode>,
    status: Option<NamedNode>,
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::issue_status::IssueStatus;

    use super::retirement_status;

    fn labels(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn an_in_progress_label_moves_its_issue_to_in_progress_unless_it_is_already_claimed() {
        // Setup
        let in_progress = labels(&["egregore:in-progress", "p1"]);
        let current = [IssueStatus::Backlog, IssueStatus::Todo, IssueStatus::InProgress, IssueStatus::InReview];

        // Execute
        let moved: Vec<Option<IssueStatus>> =
            current.into_iter().map(|status| retirement_status(&in_progress, Some(status))).collect();

        // Assert
        assert_eq!(moved, [Some(IssueStatus::InProgress), Some(IssueStatus::InProgress), None, None]);
    }

    #[test]
    fn a_triage_or_implementation_label_offers_a_backlog_issue_in_todo() {
        // Setup
        let current = [Some(IssueStatus::Backlog), None, Some(IssueStatus::InReview)];

        // Execute
        let offered = |label: &str| -> Vec<Option<IssueStatus>> {
            current.into_iter().map(|status| retirement_status(&labels(&[label]), status)).collect()
        };
        let (triage, implementation) = (offered("egregore:triage"), offered("egregore:implementation"));
        let unrelated = retirement_status(&labels(&["p1"]), Some(IssueStatus::Backlog));

        // Assert
        assert_eq!(triage, [Some(IssueStatus::Todo), Some(IssueStatus::Todo), None]);
        assert_eq!(implementation, triage);
        assert_eq!(unrelated, None);
    }
}
