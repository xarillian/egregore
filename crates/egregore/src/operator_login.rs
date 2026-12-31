//! The operator's own login at the forge, which only the daemon uses, to approve held pull requests in their name. It is no
//! [`Credential`](egregore_factory_rules::secrets::Credential), so the credential socket gives it to nobody.

use std::path::PathBuf;
use std::sync::Arc;

use egregore_factory_forge::forgejo::ForgejoAdapter;
use egregore_factory_forge::github::{GitHubAdapter, GitHubAuth};
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_rules::config::{ForgeKind, ProjectConfig};
use egregore_factory_rules::daemon::{DaemonConfig, Identity};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{CodeForge, HeadGuarded, RepoId, ShownPullRequest};
use egregore_factory_rules::secrets::Secret;
use egregore_factory_rules::triage::review_rules::maintainer_sign_off;

use crate::credentials::require_secret;
use crate::github_token::require_github_token;
use crate::live_machine::Live;
use crate::wiring::{build_forge_with_machine, forgejo_api_base};

/// Why a change of another head than the one that the operator saw is not applied.
pub(crate) const HEAD_CHANGED: &str = "The pull request changed after the window showed it.";

const AGENTS_USE_IT: &str = "Agents on this machine use your own GitHub login. Approve it on GitHub, or run egregore as a \
     GitHub App.";

/// Opens the forge of a project with the operator's login.
pub(crate) type OperatorLogins = Arc<dyn Fn(&RepoId) -> Result<OperatorLogin> + Send + Sync>;

/// The forge of one project with the operator's login.
pub(crate) struct OperatorLogin {
    /// Authenticates as the operator.
    pub(crate) forge: Box<dyn CodeForge>,
    /// The forge with the login that agents act with, or `None` when that is never the operator's.
    pub(crate) agents: Option<Box<dyn CodeForge>>,
    /// The login whose approval review triage accepts.
    pub(crate) maintainer: String,
}

impl OperatorLogin {
    /// Returns an error unless the login is the maintainer's and no agent uses it.
    pub(crate) fn check(&self) -> Result<()> {
        let login = self.forge.authenticated_actor()?.login;
        if let Some(agents) = &self.agents
            && agents.authenticated_actor()?.login.eq_ignore_ascii_case(&login)
        {
            return Err(refused(format!(
                "Agents act as `{login}` on this machine, so egregore cannot approve in your name."
            )));
        }
        if !login.eq_ignore_ascii_case(&self.maintainer) {
            let (repo, maintainer) = (self.forge.repo_id(), &self.maintainer);
            return Err(refused(format!("Your login is `{login}`, but the maintainer of {repo} is `{maintainer}`.")));
        }
        Ok(())
    }

    /// Approves the version that `shown` names, unless the maintainer approved it already.
    pub(crate) fn approve(&self, shown: &ShownPullRequest) -> Result<()> {
        self.check()?;
        let ShownPullRequest { number, head_sha, .. } = shown;
        if self.forge.get_pull_request(*number)?.head_sha != *head_sha {
            return Err(refused(HEAD_CHANGED));
        }
        if maintainer_sign_off(&self.maintainer, head_sha, &self.forge.list_pr_reviews(*number)?).is_some() {
            return Ok(());
        }
        match self.forge.approve_pull_request(*number, head_sha)? {
            HeadGuarded::Applied => Ok(()),
            HeadGuarded::HeadMoved => Err(refused(HEAD_CHANGED)),
        }
    }
}

fn refused(why: impl Into<String>) -> Error {
    Error::Validation(why.into())
}

/// Returns the logins of the operator for the projects in `machine`.
pub(crate) fn operator_logins_in(machine: Live<DaemonConfig>) -> OperatorLogins {
    Arc::new(move |repo| {
        let machine = machine.current();
        let config = project_config(&machine, repo)?;
        operator_login(repo, &config, &machine)
    })
}

/// Returns the manifest of `repo` over the defaults of `machine`.
pub(crate) fn project_config(machine: &DaemonConfig, repo: &RepoId) -> Result<ProjectConfig> {
    let name = repo.to_string();
    let path: Option<&PathBuf> = machine.projects.iter().find(|project| project.repo == name).map(|entry| &entry.path);
    let path = path.ok_or_else(|| Error::Config(format!("the machine config has no project {repo}")))?;
    ProjectConfig::load_layered(path, &machine.defaults)
}

fn operator_login(repo: &RepoId, config: &ProjectConfig, machine: &DaemonConfig) -> Result<OperatorLogin> {
    let host = config.forge.host.as_deref();
    let forge: Box<dyn CodeForge> = match (config.forge.kind, machine.identity()) {
        (ForgeKind::GitHub, Identity::Operator) => return Err(refused(AGENTS_USE_IT)),
        (ForgeKind::GitHub, Identity::Servitor) => {
            Box::new(GitHubAdapter::with_auth(repo.clone(), GitHubAuth::Static(require_github_token()?)))
        }
        (ForgeKind::GitLab, _) => {
            Box::new(GitLabAdapter::new(repo.clone(), host, require_secret(Secret::GitLabOperatorToken)?))
        }
        (ForgeKind::Forgejo, _) => Box::new(ForgejoAdapter::new(
            repo.clone(),
            forgejo_api_base(config)?,
            require_secret(Secret::ForgejoOperatorToken)?,
        )),
    };
    let agents = match config.forge.kind {
        // Agents act as the GitHub App, which has no login of a person.
        ForgeKind::GitHub => None,
        ForgeKind::GitLab | ForgeKind::Forgejo => Some(build_forge_with_machine(repo, config, Some(machine))?),
    };
    Ok(OperatorLogin { forge, agents, maintainer: config.tracker.effective_maintainer(repo).to_owned() })
}

#[cfg(test)]
mod tests {
    use egregore_factory_forge::github::GitHubAdapter;
    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::ports::{CodeForge, RepoId};
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    use super::{AGENTS_USE_IT, OperatorLogin, operator_login};

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("repo")
    }

    #[test]
    fn a_machine_whose_agents_use_the_operators_github_login_has_none_to_approve_with() {
        // Setup
        let machine = DaemonConfig::parse("identity = \"operator\"").expect("machine config");
        let project = ProjectConfig::parse("").expect("manifest");

        // Execute
        let login = operator_login(&repo(), &project, &machine);

        // Assert
        let refused = login.err().expect("refused").to_string();
        assert!(refused.ends_with(AGENTS_USE_IT), "{refused}");
    }

    #[test]
    fn only_the_maintainers_login_that_no_agent_uses_may_approve() {
        // Setup
        let forge_of = |login: &str| {
            let user = format!(r#"{{"login":"{login}","type":"User"}}"#);
            let server = MockHttpServer::with_handler(move |_| MockResponse::json(200, user.clone())).expect("server");
            let (base, graphql) = (server.base_url(), format!("{}/graphql", server.base_url()));
            let forge: Box<dyn CodeForge> = Box::new(GitHubAdapter::with_urls(repo(), base, graphql, "secret-token"));
            (server, forge)
        };
        let check = |operator: &str, agents: Option<&str>| {
            let (_operators, forge) = forge_of(operator);
            let agents = agents.map(forge_of);
            let (_agents, agents) = agents.map_or((None, None), |(server, forge)| (Some(server), Some(forge)));
            let login = OperatorLogin { forge, agents, maintainer: "Acme".to_owned() };
            login.check().map_err(|error| error.to_string())
        };

        // Execute
        let checked = [("acme", None), ("acme", Some("bot")), ("acme", Some("ACME")), ("mallory", None)]
            .map(|(o, a)| check(o, a));

        // Assert
        let refused = |why: &str| Err(format!("Validation error: {why}"));
        assert_eq!(
            checked,
            [
                Ok(()),
                Ok(()),
                refused("Agents act as `acme` on this machine, so egregore cannot approve in your name."),
                refused("Your login is `mallory`, but the maintainer of acme/app is `Acme`."),
            ]
        );
    }
}
