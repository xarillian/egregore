//! Web links to a repository, its issues, and its pull or merge requests, built from the checkout's remote.

use crate::config::{ForgeConfig, ForgeKind, TrackerKind};
use crate::ports::{IssueId, RepoId};

/// Returns the repository's web address, such as `https://github.com/acme/app`, or `None` when `origin_url` names no
/// host.
///
/// A GitLab `[forge] host` wins over the remote's host, since a self-hosted GitLab may clone over another name.
#[must_use]
pub fn repo_web_url(forge: &ForgeConfig, origin_url: &str, repo: &RepoId) -> Option<String> {
    let base = match (forge.kind, forge.host.as_deref()) {
        (ForgeKind::GitLab, Some(host)) => host.trim_end_matches('/').trim_end_matches("/api/v4").to_owned(),
        _ => format!("https://{}", remote_host(origin_url)?),
    };
    Some(format!("{base}/{repo}"))
}

/// Returns the web address of `issue` on a GitHub or GitLab tracker, or `None` on Linear, whose links name a
/// workspace the project config does not hold.
#[must_use]
pub fn issue_url(tracker: TrackerKind, repo_web_url: &str, issue: &IssueId) -> Option<String> {
    match (tracker, issue) {
        (TrackerKind::GitHub, IssueId::GitHub(number)) => Some(format!("{repo_web_url}/issues/{number}")),
        (TrackerKind::GitLab, IssueId::GitLab(number)) => Some(format!("{repo_web_url}/-/issues/{number}")),
        (TrackerKind::Forgejo, IssueId::Forgejo(number)) => Some(format!("{repo_web_url}/issues/{number}")),
        _ => None,
    }
}

/// Returns the web address of pull or merge request `number`.
#[must_use]
pub fn pull_request_url(forge: ForgeKind, repo_web_url: &str, number: u64) -> String {
    match forge {
        ForgeKind::GitHub => format!("{repo_web_url}/pull/{number}"),
        ForgeKind::GitLab => format!("{repo_web_url}/-/merge_requests/{number}"),
        ForgeKind::Forgejo => format!("{repo_web_url}/pulls/{number}"),
    }
}

/// Reads the host from an HTTPS, `ssh://`, or scp-style (`git@host:path`) remote, dropping any user and SSH port.
fn remote_host(origin_url: &str) -> Option<&str> {
    let url = origin_url.trim();
    let host = if let Some((scheme, rest)) = url.split_once("://") {
        let host_port = rest.split('/').next()?.rsplit('@').next()?;
        if scheme == "ssh" { host_port.split(':').next()? } else { host_port }
    } else {
        let (authority, _path) = url.split_once(':')?;
        if authority.contains('/') {
            return None;
        }
        authority.rsplit('@').next()?
    };
    (!host.is_empty()).then_some(host)
}

#[cfg(test)]
mod tests {
    use super::{issue_url, pull_request_url, repo_web_url};
    use crate::config::{ForgeConfig, ForgeKind, TrackerKind};
    use crate::ports::{IssueId, RepoId};

    fn github() -> ForgeConfig {
        ForgeConfig { kind: ForgeKind::GitHub, host: None }
    }

    fn repo(slug: &str) -> RepoId {
        RepoId::parse(slug).expect("repo")
    }

    #[test]
    fn github_links_come_from_https_and_scp_remotes() {
        let https = repo_web_url(&github(), "https://github.com/acme/app.git", &repo("acme/app"));
        let scp = repo_web_url(&github(), "git@github.com:acme/app.git", &repo("acme/app"));

        assert_eq!(https.as_deref(), Some("https://github.com/acme/app"));
        assert_eq!(scp.as_deref(), Some("https://github.com/acme/app"));
        assert_eq!(
            issue_url(TrackerKind::GitHub, "https://github.com/acme/app", &IssueId::GitHub(7)).as_deref(),
            Some("https://github.com/acme/app/issues/7")
        );
        assert_eq!(
            pull_request_url(ForgeKind::GitHub, "https://github.com/acme/app", 9),
            "https://github.com/acme/app/pull/9"
        );
    }

    #[test]
    fn gitlab_links_use_dash_paths_and_drop_the_ssh_port_and_user() {
        let gitlab = ForgeConfig { kind: ForgeKind::GitLab, host: None };

        let base =
            repo_web_url(&gitlab, "ssh://git@gitlab.example.com:2222/group/sub/repo.git", &repo("group/sub/repo"))
                .expect("base");

        assert_eq!(base, "https://gitlab.example.com/group/sub/repo");
        assert_eq!(
            issue_url(TrackerKind::GitLab, &base, &IssueId::GitLab(4)).as_deref(),
            Some("https://gitlab.example.com/group/sub/repo/-/issues/4")
        );
        assert_eq!(
            pull_request_url(ForgeKind::GitLab, &base, 5),
            "https://gitlab.example.com/group/sub/repo/-/merge_requests/5"
        );
    }

    #[test]
    fn a_configured_gitlab_host_wins_over_the_remote_host() {
        let gitlab = ForgeConfig { kind: ForgeKind::GitLab, host: Some("https://gitlab.internal/api/v4/".to_owned()) };

        let base = repo_web_url(&gitlab, "git@ssh.gitlab.internal:team/app.git", &repo("team/app"));

        assert_eq!(base.as_deref(), Some("https://gitlab.internal/team/app"));
    }

    #[test]
    fn linear_issues_and_hostless_remotes_get_no_link() {
        assert_eq!(
            issue_url(TrackerKind::Linear, "https://github.com/acme/app", &IssueId::Linear("ENG-1".to_owned())),
            None
        );
        assert_eq!(repo_web_url(&github(), "/srv/git/app", &repo("acme/app")), None);
    }
}
