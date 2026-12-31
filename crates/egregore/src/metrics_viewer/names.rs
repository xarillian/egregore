//! The names that projects, issues, pull requests, and agents have in the published tables.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_divining_domain::{ParentKind, ParentRef};
use egregore_factory_ledger::{RecordedIssue, RecordedPullRequest};
use egregore_factory_rules::daemon::ProjectEntry;
use egregore_factory_rules::ports::RepoId;
use oneironautics::role::{IMPLEMENT, OTHER};

/// The project of whatever belongs to no repository that egregore knows.
pub(super) const OTHER_PROJECT: &str = "other";

/// The configured projects and their published names.
#[derive(Debug)]
pub(super) struct ProjectNames {
    by_repo: HashMap<String, String>,
    by_directory: HashMap<PathBuf, String>,
}

impl ProjectNames {
    pub(super) fn new(projects: &[ProjectEntry]) -> Self {
        let mut uses: HashMap<&str, usize> = HashMap::new();
        for project in projects {
            *uses.entry(short_name(&project.repo)).or_default() += 1;
        }
        let name = |project: &ProjectEntry| {
            let short = short_name(&project.repo);
            let is_taken = short == OTHER_PROJECT || uses.get(short).is_some_and(|uses| *uses > 1);
            if is_taken { project.repo.clone() } else { short.to_owned() }
        };
        // The memory log holds resolved paths. A checkout that is gone keeps the path of the config.
        let directory =
            |project: &ProjectEntry| fs::canonicalize(&project.path).unwrap_or_else(|_missing| project.path.clone());
        Self {
            by_repo: projects.iter().map(|project| (project.repo.clone(), name(project))).collect(),
            by_directory: projects.iter().map(|project| (directory(project), name(project))).collect(),
        }
    }

    /// Returns the name of `repo`: its short name when the machine config lists it, `repo` itself when that is an
    /// `owner/repo`, and `other` for any other text.
    pub(super) fn of_repo(&self, repo: &str) -> String {
        match self.by_repo.get(repo) {
            Some(name) => name.clone(),
            None if RepoId::parse(repo).is_ok() => repo.to_owned(),
            None => OTHER_PROJECT.to_owned(),
        }
    }

    /// Returns the name of the configured project whose main checkout is `directory`.
    pub(super) fn of_directory(&self, directory: &str) -> Option<&str> {
        self.by_directory.get(Path::new(directory)).map(String::as_str)
    }

    /// Returns the published name of `project`, which is an `owner/repo` or a published name already.
    pub(super) fn published(&self, project: &str) -> String {
        self.by_repo.get(project).cloned().unwrap_or_else(|| project.to_owned())
    }
}

fn short_name(repo: &str) -> &str {
    repo.rsplit_once('/').map_or(repo, |(_, name)| name)
}

/// Returns what identifies `issue`, such as `#42` or `OPS-7`, among the issues of every project: `egregore#42` or
/// `egregore/OPS-7`.
pub(super) fn issue_name(project: &str, issue: &str) -> String {
    if issue.starts_with('#') { format!("{project}{issue}") } else { format!("{project}/{issue}") }
}

pub(super) fn pull_request_name(project: &str, number: u64) -> String {
    format!("{project}#{number}")
}

/// Returns the kind of agent that held a session with `role` and `origin`.
pub(super) fn agent_name(role: &str, origin: Option<&str>) -> String {
    let name = match (role, origin) {
        (IMPLEMENT, _) => "implementation",
        (OTHER, Some("egregore")) => "bespoke",
        (OTHER, Some("outside")) => "outside",
        (role, _) => role,
    };
    name.to_owned()
}

/// Finds the issue that a verdict, an answer, or a run is about, among what the ledger recorded. Issues are in their
/// display form, such as `#42` or `OPS-7`.
#[derive(Debug)]
pub(super) struct RecordedWork {
    /// The issues with each number in a repository, which is the last part of a Linear identifier.
    issues_with_number: HashMap<(String, u64), Vec<String>>,
    /// The repository and the issue under the name that the board gives a Linear issue, such as `acme/appOPS-7`.
    linear_issues: HashMap<String, (String, String)>,
    issue_of_pull_request: HashMap<(String, u64), Option<String>>,
}

impl RecordedWork {
    pub(super) fn new(issues: Vec<RecordedIssue>, pull_requests: Vec<RecordedPullRequest>) -> Self {
        let issue_of_pull_request =
            pull_requests.into_iter().map(|recorded| ((recorded.repo, recorded.number), recorded.issue)).collect();
        let mut issues_with_number: HashMap<(String, u64), Vec<String>> = HashMap::new();
        let mut linear_issues = HashMap::new();
        for RecordedIssue { repo, issue, .. } in issues {
            if let Some(number) = issue.rsplit(['#', '-']).next().and_then(|number| number.parse().ok()) {
                issues_with_number.entry((repo.clone(), number)).or_default().push(issue.clone());
            }
            if !issue.starts_with('#') {
                linear_issues.insert(format!("{repo}{issue}"), (repo, issue));
            }
        }
        Self { issues_with_number, linear_issues, issue_of_pull_request }
    }

    pub(super) fn issue_of_pull_request(&self, repo: &str, number: u64) -> Option<String> {
        self.issue_of_pull_request.get(&(repo.to_owned(), number)).cloned().flatten()
    }

    /// Returns the issue of `repo` with `number`: `#7`, or the only Linear issue whose identifier ends in `-7`.
    pub(super) fn issue_with_number(&self, repo: &str, number: u64) -> Option<String> {
        let issues = self.issues_with_number.get(&(repo.to_owned(), number))?;
        let numbered = issues.iter().find(|issue| issue.starts_with('#'));
        let only = if let [issue] = issues.as_slice() { Some(issue) } else { None };
        numbered.or(only).cloned()
    }

    /// Returns the repository that `parent` names, and its issue. A number of unknown kind is a pull request if one has
    /// that number, and else an issue.
    pub(super) fn subject(&self, parent: &ParentRef) -> Option<(String, Option<String>)> {
        if let Some((repo, number)) = parent.name.rsplit_once('#')
            && let Ok(number) = number.parse()
        {
            let of_pull_request = || self.issue_of_pull_request.get(&(repo.to_owned(), number)).cloned();
            let issue = match parent.kind {
                Some(ParentKind::Issue) => self.issue_with_number(repo, number),
                Some(ParentKind::PullRequest) => self.issue_of_pull_request(repo, number),
                None => of_pull_request().unwrap_or_else(|| self.issue_with_number(repo, number)),
            };
            return Some((repo.to_owned(), issue));
        }
        self.linear_issues.get(&parent.name).map(|(repo, issue)| (repo.clone(), Some(issue.clone())))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use egregore_divining_domain::{ParentKind, ParentRef};
    use egregore_factory_ledger::{RecordedIssue, RecordedPullRequest};
    use egregore_factory_rules::daemon::ProjectEntry;
    use proptest::prelude::*;

    use super::{ProjectNames, RecordedWork};

    #[test]
    fn a_number_that_an_issue_and_a_pull_request_share_is_read_as_the_kind_of_the_reference() {
        // Setup
        let issue = |number: &str| RecordedIssue {
            repo: "acme/app".to_owned(),
            issue: number.to_owned(),
            title: String::new(),
            state: "open".to_owned(),
            opened_at: 0,
            closed_at: None,
        };
        let pull_request = RecordedPullRequest {
            repo: "acme/app".to_owned(),
            number: 7,
            issue: Some("#42".to_owned()),
            title: None,
            state: "open".to_owned(),
            opened_at: None,
            merged_at: None,
        };
        let work = RecordedWork::new(vec![issue("#7"), issue("#42")], vec![pull_request]);
        let issue_of = |kind| {
            let (_, issue) = work.subject(&ParentRef { name: "acme/app#7".to_owned(), kind }).expect("repository");
            issue
        };

        // Execute
        let read = [Some(ParentKind::Issue), Some(ParentKind::PullRequest), None].map(issue_of);

        // Assert
        assert_eq!(read, ["#7", "#42", "#42"].map(|issue| Some(issue.to_owned())));
    }

    proptest! {
           #[test]
           fn two_repositories_never_share_a_published_name(
               configured in prop::collection::btree_set("[ab]{1}/(app|web|other)", 0..5),
               unlisted in prop::collection::btree_set("[ab]{1}/(app|web|other)", 0..5),
           ) {
               // Setup
               let entry = |repo: &String| ProjectEntry {
                   repo: repo.clone(),
                   path: PathBuf::from("/none").join(repo),
                   max_concurrent: None,
                   archons: Vec::new(),
    agents: egregore_config::environment::AgentsConfig::new(),
               };
               let names = ProjectNames::new(&configured.iter().map(entry).collect::<Vec<_>>());
               let repos: BTreeSet<&String> = configured.union(&unlisted).collect();

               // Execute
               let mut published: BTreeSet<String> = repos.iter().map(|repo| names.of_repo(repo)).collect();
               published.insert(names.of_repo("no repository"));

               // Assert
               prop_assert_eq!(published.len(), repos.len() + 1);
           }
       }
}
