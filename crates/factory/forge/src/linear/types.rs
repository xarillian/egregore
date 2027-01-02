use serde::Deserialize;

use super::relations::FINISHED_TYPES;
use crate::offered_issue::OfferedIssue;

/// Linear's `/oauth/token` answer, which follows OAuth's snake_case field names, unlike its camelCase GraphQL API.
#[derive(Debug, Deserialize)]
pub(super) struct OAuthTokenResponse {
    pub(super) access_token: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct IssueQueryData {
    pub(super) issue: Option<RawLinearIssue>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawLinearIssue {
    pub(super) id: String,
    pub(super) identifier: String,
    pub(super) title: String,
    pub(super) description: Option<String>,
    pub(super) state: NamedNode,
    pub(super) assignee: Option<IdNode>,
    pub(super) labels: Nodes<NamedNode>,
    pub(super) comments: Nodes<RawLinearComment>,
    pub(super) inverse_relations: Nodes<RawInverseRelation>,
    pub(super) team: RawTeam,
}

#[derive(Debug, Deserialize)]
pub(super) struct Nodes<T> {
    pub(super) nodes: Vec<T>,
}

impl<T> Default for Nodes<T> {
    fn default() -> Self {
        Self { nodes: Vec::new() }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct NamedNode {
    pub(super) name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawLinearComment {
    pub(super) body: String,
    pub(super) created_at: String,
    pub(super) user: Option<RawLinearUser>,
}

impl RawLinearComment {
    /// Whether the account that reads the comment wrote it.
    pub(super) fn is_own(&self) -> bool {
        self.user.as_ref().is_some_and(|user| user.is_me == Some(true))
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawLinearUser {
    pub(super) name: String,
    pub(super) app: Option<bool>,
    is_me: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawInverseRelation {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) issue: RawRelatedIssue,
}

impl RawInverseRelation {
    /// Returns whether the related issue still blocks this one.
    pub(super) fn is_open_blocker(&self) -> bool {
        self.kind == "blocks" && !FINISHED_TYPES.contains(&self.issue.state.kind.as_str())
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RawRelatedIssue {
    pub(super) identifier: String,
    pub(super) state: RawStateType,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawStateType {
    #[serde(rename = "type")]
    pub(super) kind: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawTeam {
    pub(super) id: String,
    pub(super) key: String,
    pub(super) states: Nodes<RawWorkflowState>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawWorkflowState {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(rename = "type")]
    pub(super) kind: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct IssueLabelsData {
    pub(super) issue_labels: Nodes<RawIssueLabel>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawIssueLabel {
    pub(super) id: String,
    pub(super) team: Option<IdNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct IssueLabelCreateData {
    pub(super) issue_label_create: LabelCreatePayload,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LabelCreatePayload {
    pub(super) success: bool,
    pub(super) issue_label: Option<IdNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct IssueUpdateData {
    pub(super) issue_update: SuccessFlag,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CommentCreateData {
    pub(super) comment_create: SuccessFlag,
}

#[derive(Debug, Deserialize)]
pub(super) struct SuccessFlag {
    pub(super) success: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawIssueHistory {
    #[serde(default)]
    pub(super) created_at: String,
    pub(super) from_state: Option<NamedNode>,
    pub(super) to_state: Option<NamedNode>,
    pub(super) actor: Option<RawHistoryUser>,
    pub(super) bot_actor: Option<RawBotActor>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawHistoryUser {
    pub(super) name: String,
    pub(super) display_name: Option<String>,
    pub(super) email: Option<String>,
    pub(super) app: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawBotActor {
    pub(super) name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OpenLinearIssueNode {
    pub(super) identifier: String,
    pub(super) title: String,
    pub(super) priority: u8,
    pub(super) created_at: String,
    pub(super) branch_name: String,
    pub(super) state: NamedNode,
    pub(super) labels: Nodes<NamedNode>,
    pub(super) inverse_relations: Nodes<RawInverseRelation>,
    #[serde(default)]
    pub(super) history: Nodes<RawIssueHistory>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OfferedLinearIssue {
    labels: Nodes<NamedNode>,
    creator: Option<DisplayedUser>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DisplayedUser {
    display_name: String,
}

impl OfferedLinearIssue {
    pub(super) fn offered(self) -> OfferedIssue {
        OfferedIssue {
            labels: self.labels.nodes.into_iter().map(|label| label.name).collect(),
            creator: self.creator.map(|user| user.display_name),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct TeamLookupData {
    pub(super) teams: Nodes<RawTeam>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ViewerData {
    pub(super) viewer: IdNode,
}

#[derive(Debug, Deserialize)]
pub(super) struct ProjectLookupData {
    pub(super) projects: Nodes<IdNode>,
}

#[derive(Debug, Deserialize)]
pub(super) struct IdNode {
    pub(super) id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct IssueCreateData {
    pub(super) issue_create: IssueCreatePayload,
}

#[derive(Debug, Deserialize)]
pub(super) struct IssueCreatePayload {
    pub(super) success: bool,
    pub(super) issue: Option<IdentifierNode>,
}

#[derive(Debug, Deserialize)]
pub(super) struct IdentifierNode {
    pub(super) identifier: String,
}
