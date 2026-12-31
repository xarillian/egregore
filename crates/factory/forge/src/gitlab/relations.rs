//! Reads a GitLab project's issues and their blockers for the dependency graph.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::EgregoreLabel;
use egregore_factory_rules::ports::{FinishedIssues, Membership, Progress, RelatedIssue};

use super::GitLabAdapter;
use super::types::GitLabIssueLink;

/// Labels that hold a GitLab issue's stage, any of which names its status on the graph.
const STATUS_LABELS: [EgregoreLabel; 5] = [
    EgregoreLabel::Triage,
    EgregoreLabel::UnderSpecified,
    EgregoreLabel::Implementation,
    EgregoreLabel::InProgress,
    EgregoreLabel::Review,
];

impl GitLabAdapter {
    /// Lists the project's open issues, and its closed ones when `finished` asks for all, then every issue that blocks
    /// one of them. GitLab lists links per issue, so this reads one page of links for each listed issue and for each
    /// blocker.
    pub(super) fn blocking_relations(&self, finished: FinishedIssues) -> Result<Vec<RelatedIssue>> {
        let own = self.repo.to_string();
        let state = match finished {
            FinishedIssues::Blocking => "opened",
            FinishedIssues::All => "all",
        };
        let listed: Vec<ListedIssue> =
            self.rest_pages(&format!("/projects/{}/issues?state={state}", self.encoded_project()))?;
        let mut related = Vec::new();
        let mut blockers: BTreeMap<String, GitLabIssueLink> = BTreeMap::new();
        for issue in listed {
            let mut blocked_by = Vec::new();
            for link in self.issue_links(&own, issue.iid)?.into_iter().filter(|link| link.link_type == "is_blocked_by")
            {
                let reference = full_reference(&link)?.to_owned();
                blocked_by.push(key(&own, &reference));
                blockers.entry(reference).or_insert(link);
            }
            related.push(RelatedIssue {
                key: format!("#{}", issue.iid),
                status: self.status(&issue.state, &issue.labels),
                progress: progress(&issue.state, &issue.labels),
                membership: Membership::Inside,
                title: issue.title,
                url: Some(issue.web_url),
                blocked_by,
            });
        }
        let listed: BTreeSet<String> = related.iter().map(|issue| issue.key.clone()).collect();
        for (reference, blocker) in blockers {
            if listed.contains(&key(&own, &reference)) {
                continue;
            }
            related.push(self.blocker(&own, &reference, blocker)?);
        }
        Ok(related)
    }

    fn status(&self, state: &str, labels: &[String]) -> String {
        if is_closed(state) {
            return "Closed".to_owned();
        }
        STATUS_LABELS
            .into_iter()
            .map(|label| self.label_name(label))
            .find(|name| labels.iter().any(|label| label == name))
            .map_or_else(|| "Open".to_owned(), str::to_owned)
    }

    fn blocker(&self, own: &str, reference: &str, link: GitLabIssueLink) -> Result<RelatedIssue> {
        let project = reference.rsplit_once('#').map_or(reference, |(project, _)| project);
        let mut blocked_by = Vec::new();
        for upstream in self.issue_links(project, link.iid)?.iter().filter(|link| link.link_type == "is_blocked_by") {
            blocked_by.push(key(own, full_reference(upstream)?));
        }
        Ok(RelatedIssue {
            membership: if project == own { Membership::Inside } else { Membership::Outside },
            key: key(own, reference),
            status: self.status(&link.state, &link.labels),
            progress: progress(&link.state, &link.labels),
            title: link.title,
            url: link.web_url,
            blocked_by,
        })
    }
}

fn full_reference(link: &GitLabIssueLink) -> Result<&str> {
    link.references
        .as_ref()
        .map(|references| references.full.as_str())
        .ok_or_else(|| Error::Tracker(format!("GitLab linked issue {} carries no reference", link.iid)))
}

/// Returns `#12` for an issue of `own` project, else its full `group/project#12` reference.
fn key(own: &str, reference: &str) -> String {
    match reference.rsplit_once('#') {
        Some((project, iid)) if project == own => format!("#{iid}"),
        _ => reference.to_owned(),
    }
}

pub(super) fn is_closed(state: &str) -> bool {
    state.eq_ignore_ascii_case("closed")
}

fn progress(state: &str, labels: &[String]) -> Progress {
    if is_closed(state) {
        return Progress::Finished;
    }
    let started = [EgregoreLabel::InProgress, EgregoreLabel::Review];
    if started.iter().any(|stage| labels.iter().any(|label| label == stage.name())) {
        Progress::Started
    } else {
        Progress::NotStarted
    }
}

#[derive(Debug, Deserialize)]
struct ListedIssue {
    iid: u64,
    title: String,
    state: String,
    #[serde(default)]
    labels: Vec<String>,
    web_url: String,
}
