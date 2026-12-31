#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Issue tracker and code forge adapters for GitHub, GitLab, and Linear.

mod feedback;
pub mod forgejo;
pub mod github;
pub mod gitlab;
pub mod http;
pub mod linear;

mod offered_issue;
mod updated_issue;

#[cfg(test)]
mod approval_tests;
#[cfg(test)]
mod find_issue_tests;
#[cfg(test)]
mod issue_state_tests;
#[cfg(test)]
mod pickup_tests;
#[cfg(test)]
mod round_trip_tests;
#[cfg(test)]
mod testing;
#[cfg(test)]
mod updated_issue_tests;

#[cfg(test)]
mod tests {
    use egregore_factory_rules::ports::{CodeForge, RepoId};

    use crate::forgejo::ForgejoAdapter;
    use crate::github::GitHubAdapter;
    use crate::gitlab::GitLabAdapter;

    #[test]
    fn a_pull_request_page_is_on_the_host_that_serves_the_forge() {
        // Setup
        let repo = RepoId::parse("acme/app").expect("repo");
        let github = GitHubAdapter::new(repo.clone(), "token");
        let gitlab = GitLabAdapter::new(repo.clone(), Some("https://gitlab.acme.example"), "token");
        let forgejo = ForgejoAdapter::new(repo, "https://git.acme.example/api/v1", "token");
        let forges: [&dyn CodeForge; 3] = [&github, &gitlab, &forgejo];

        // Execute
        let pages = forges.map(|forge| forge.pull_request_url(7));

        // Assert
        assert_eq!(
            pages,
            [
                "https://github.com/acme/app/pull/7",
                "https://gitlab.acme.example/acme/app/-/merge_requests/7",
                "https://git.acme.example/acme/app/pulls/7",
            ]
        );
    }
}
