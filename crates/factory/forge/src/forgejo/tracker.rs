//! Read helpers the staged Forgejo tracker maps onto domain types.

use std::collections::BTreeMap;

use egregore_factory_rules::daemon::Stage;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{CommentAuthorKind, IssueComment, IssueId, Membership, Progress, RelatedIssue};

use super::ForgejoAdapter;
use super::types::ForgejoComment;
use super::types::ForgejoIssue;

impl ForgejoAdapter {
    /// Returns the issue's comments, reading an author whose login ends in `[bot]` as a bot.
    pub(super) fn issue_comments(&self, number: u64) -> Result<Vec<IssueComment>> {
        let comments: Vec<ForgejoComment> =
            self.rest_pages(&format!("{}/issues/{number}/comments", self.encoded_repo()))?;
        Ok(comments
            .into_iter()
            .map(|comment| {
                let login = comment.user.map(|user| user.login).unwrap_or_default();
                let author_kind =
                    if login.ends_with("[bot]") { CommentAuthorKind::Bot } else { CommentAuthorKind::Human };
                IssueComment {
                    author: login,
                    body: comment.body.unwrap_or_default(),
                    created_at: comment.created_at,
                    author_kind,
                }
            })
            .collect())
    }

    /// Returns the keys of the open issues that block `number`.
    pub(super) fn open_blockers(&self, number: u64) -> Result<Vec<String>> {
        let blockers = self.dependencies(number)?;
        Ok(blockers.iter().filter(|issue| !issue.is_closed()).map(|issue| self.key_of(issue)).collect())
    }

    /// Returns the keys of the issues that block `number`, closed ones included.
    pub(super) fn blocked_by(&self, number: u64) -> Result<Vec<String>> {
        Ok(self.dependencies(number)?.iter().map(|issue| self.key_of(issue)).collect())
    }

    /// Returns `#12` for an issue of this repository, else `owner/repo#12`.
    pub(super) fn key_of(&self, issue: &ForgejoIssue) -> String {
        match issue.repository.as_ref().and_then(|repository| repository.full_name.as_deref()) {
            Some(full_name) if full_name.eq_ignore_ascii_case(&self.repo.to_string()) => format!("#{}", issue.number),
            Some(full_name) => format!("{full_name}#{}", issue.number),
            None => format!("#{}", issue.number),
        }
    }

    /// Maps a Forgejo issue to a dependency-graph node, with its stage read from the ledger's `stages`.
    pub(super) fn related_issue(
        &self,
        issue: &ForgejoIssue,
        stages: &BTreeMap<IssueId, Stage>,
    ) -> Result<RelatedIssue> {
        let stage = stages.get(&IssueId::Forgejo(issue.number)).copied();
        let inside = issue
            .repository
            .as_ref()
            .and_then(|repository| repository.full_name.as_deref())
            .is_none_or(|full_name| full_name.eq_ignore_ascii_case(&self.repo.to_string()));
        Ok(RelatedIssue {
            key: self.key_of(issue),
            title: issue.title.clone(),
            status: status(issue, stage),
            progress: progress(issue, stage),
            membership: if inside { Membership::Inside } else { Membership::Outside },
            url: issue.html_url.clone(),
            blocked_by: self.blocked_by(issue.number)?,
        })
    }
}

fn status(issue: &ForgejoIssue, stage: Option<Stage>) -> String {
    if issue.is_closed() {
        return "Closed".to_owned();
    }
    stage.map_or_else(|| "Open".to_owned(), |stage| stage.as_str().to_owned())
}

fn progress(issue: &ForgejoIssue, stage: Option<Stage>) -> Progress {
    if issue.is_closed() {
        return Progress::Finished;
    }
    match stage {
        Some(Stage::InProgress | Stage::InReview) => Progress::Started,
        _ => Progress::NotStarted,
    }
}
