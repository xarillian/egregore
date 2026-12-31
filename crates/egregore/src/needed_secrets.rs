//! Works out which secrets the polled projects need, and what stops working without each.

use std::fmt;

use egregore_contracts::keys::KeyLoss;
use egregore_factory_rules::config::{ClassifierBackendKind, ForgeKind, ReviewRuns, SnagTarget, TrackerKind};
use egregore_factory_rules::daemon::{DaemonConfig, Identity};
use egregore_factory_rules::decision::{DecisionChoice, choose_decision_model};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::RepoId;
use egregore_factory_rules::secrets::Secret;

use crate::credentials::{github_secrets, linear_secrets, missing_secret};
use crate::wiring::LoadedProject;

/// A secret that a polled project needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SecretNeed {
    pub(crate) secret: Secret,
    pub(crate) project: RepoId,
    /// The project and why it needs the secret, as a clause: `acme/widgets is on Forgejo`.
    pub(crate) reason: String,
    pub(crate) without: Without,
}

/// What stops working without a secret. Displays as a clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Without {
    NoAgents,
    GhLoginOrNoAgents,
    GhLoginOrNoSnags,
    NoSnags,
    NoTriage,
    GhLoginOrNoApprovals,
    NoApprovals,
}

impl Without {
    /// Returns whether egregore runs without the secret, and nothing else can stand in for it.
    const fn is_worth_a_warning(self) -> bool {
        match self {
            Self::NoSnags | Self::NoTriage | Self::NoApprovals => true,
            Self::NoAgents | Self::GhLoginOrNoAgents | Self::GhLoginOrNoSnags | Self::GhLoginOrNoApprovals => false,
        }
    }

    /// Returns what stops when neither the secret nor a stand-in is there.
    pub(crate) const fn loss(self) -> KeyLoss {
        match self {
            Self::NoAgents | Self::GhLoginOrNoAgents => KeyLoss::Agents,
            Self::GhLoginOrNoSnags | Self::NoSnags => KeyLoss::Snags,
            Self::NoTriage => KeyLoss::Triage,
            Self::GhLoginOrNoApprovals | Self::NoApprovals => KeyLoss::Approvals,
        }
    }
}

impl fmt::Display for Without {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoAgents => "agents cannot work on it",
            Self::GhLoginOrNoAgents => "egregore uses the `gh` login, and agents cannot work on it if there is none",
            Self::GhLoginOrNoSnags => "its agents' snags are not filed unless `gh` is logged in",
            Self::NoSnags => "its agents' snags are not filed",
            Self::NoTriage => "its triage will fail",
            Self::GhLoginOrNoApprovals => "you cannot approve its pull requests in the window unless `gh` is logged in",
            Self::NoApprovals => "you cannot approve its pull requests in the window",
        })
    }
}

/// Returns each secret that `projects` need under `daemon_cfg`, once per project.
pub(crate) fn needed_secrets(daemon_cfg: &DaemonConfig, projects: &[LoadedProject]) -> Vec<SecretNeed> {
    projects.iter().flat_map(|project| project_needs(daemon_cfg, project)).collect()
}

/// Returns each secret that `project` needs, once.
pub(crate) fn project_needs(daemon_cfg: &DaemonConfig, project: &LoadedProject) -> Vec<SecretNeed> {
    ProjectNeeds::of(project, daemon_cfg).needs
}

/// The secrets one project needs, each for the first reason found.
struct ProjectNeeds<'p> {
    project: &'p LoadedProject,
    identity: Identity,
    needs: Vec<SecretNeed>,
}

impl<'p> ProjectNeeds<'p> {
    fn of(project: &'p LoadedProject, daemon_cfg: &DaemonConfig) -> Self {
        let mut needs = Self { project, identity: daemon_cfg.identity(), needs: Vec::new() };
        needs.add_forge();
        needs.add_tracker();
        needs.add_snags();
        needs.add_operator_login();
        if triages_in_daemon(project) && decides_with_jev(daemon_cfg, project) {
            needs.add(&[Secret::TypesafeApiKey], "triages with Jev", Without::NoTriage);
        }
        needs
    }

    fn add_forge(&mut self) {
        match self.project.config.forge.kind {
            ForgeKind::GitHub => self.add(github_secrets(self.identity), "is on GitHub", Without::GhLoginOrNoAgents),
            ForgeKind::GitLab => self.add(&[Secret::GitLabToken], "is on GitLab", Without::NoAgents),
            ForgeKind::Forgejo => self.add(&[Secret::ForgejoToken], "is on Forgejo", Without::NoAgents),
        }
    }

    fn add_tracker(&mut self) {
        match self.project.config.tracker.kind {
            TrackerKind::GitHub => self.add(github_secrets(self.identity), "is on GitHub", Without::GhLoginOrNoAgents),
            TrackerKind::GitLab => self.add(&[Secret::GitLabToken], "is on GitLab", Without::NoAgents),
            TrackerKind::Linear => {
                self.add(linear_secrets(self.identity), "tracks issues in Linear", Without::NoAgents)
            }
            TrackerKind::Forgejo => self.add(&[Secret::ForgejoToken], "is on Forgejo", Without::NoAgents),
        }
    }

    fn add_snags(&mut self) {
        match self.project.config.snags.target {
            // The project's tracker already needs its secret, and the ledger needs none.
            SnagTarget::Tracker | SnagTarget::Ledger => {}
            SnagTarget::GitHub(_) => {
                self.add(github_secrets(self.identity), "files snags on GitHub", Without::GhLoginOrNoSnags)
            }
            SnagTarget::Linear { .. } => {
                self.add(linear_secrets(self.identity), "files snags in Linear", Without::NoSnags)
            }
        }
    }

    /// Adds the token that approves in the name of the operator. A machine that acts as the operator on GitHub has none
    /// that its agents do not use too.
    fn add_operator_login(&mut self) {
        let (secret, without) = match (self.project.config.forge.kind, self.identity) {
            (ForgeKind::GitHub, Identity::Operator) => return,
            (ForgeKind::GitHub, Identity::Servitor) => (Secret::GitHubToken, Without::GhLoginOrNoApprovals),
            (ForgeKind::GitLab, _) => (Secret::GitLabOperatorToken, Without::NoApprovals),
            (ForgeKind::Forgejo, _) => (Secret::ForgejoOperatorToken, Without::NoApprovals),
        };
        self.add(&[secret], "holds pull requests for your approval", without);
    }

    fn add(&mut self, secrets: &[Secret], does: &str, without: Without) {
        for &secret in secrets {
            if self.needs.iter().all(|need| need.secret != secret) {
                let repo = &self.project.repo;
                self.needs.push(SecretNeed {
                    secret,
                    project: repo.clone(),
                    reason: format!("{repo} {does}"),
                    without,
                });
            }
        }
    }
}

fn triages_in_daemon(project: &LoadedProject) -> bool {
    project.config.tracker.kind.triages_at_pickup() || project.config.review.runs == ReviewRuns::Daemon
}

fn decides_with_jev(daemon_cfg: &DaemonConfig, project: &LoadedProject) -> bool {
    let choice = choose_decision_model(None, &project.config.classifier, daemon_cfg.decision.as_ref());
    matches!(choice, Ok(DecisionChoice::Classifier(classifier)) if classifier.backend == ClassifierBackendKind::Jev)
}

/// Returns why agents cannot work on the project that has `needs`: the first secret it cannot run without that `require`
/// does not get. Returns `None` when the project can run.
pub(crate) fn why_it_waits(needs: &[SecretNeed], require: impl Fn(Secret) -> Result<String>) -> Option<String> {
    needs
        .iter()
        .filter(|need| need.without.loss() == KeyLoss::Agents)
        .find_map(|need| require(need.secret).err())
        .map(Error::into_reason)
}

/// Returns a warning for each of `needs` that egregore starts without but `look_up` cannot get, naming what goes
/// without it. These secrets are optional, so the operator sets only the ones their machine uses.
pub(crate) fn unset_optional_secrets(
    needs: &[SecretNeed],
    look_up: impl Fn(Secret) -> Result<Option<String>>,
) -> Vec<String> {
    needs
        .iter()
        .filter(|need| need.without.is_worth_a_warning())
        .filter_map(|SecretNeed { secret, reason, without, .. }| match look_up(*secret) {
            Ok(Some(_)) => None,
            Ok(None) => Some(format!("{reason}, but {without}: {}", missing_secret(*secret))),
            Err(err) => Some(format!("{reason}, but {without}: {err}")),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::error::{Error, Result};
    use egregore_factory_rules::ports::RepoId;
    use egregore_factory_rules::secrets::Secret;

    use super::{needed_secrets, unset_optional_secrets, why_it_waits};
    use crate::wiring::LoadedProject;

    const SERVITOR: &str = "identity = \"servitor\"\n";
    const LINEAR_SNAGS: &str = "[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"\n";
    const NO_JEV: &str = "\n[classifier]\nbackend = \"harness\"\n";

    fn machine(toml: &str) -> DaemonConfig {
        DaemonConfig::parse(toml).expect("machine config parses")
    }

    fn project(manifest: &str) -> LoadedProject {
        LoadedProject {
            repo: RepoId::parse("acme/widgets").expect("repo"),
            path: PathBuf::from("/tmp/widgets"),
            config: ProjectConfig::parse(&format!("default_branch = \"main\"\n{manifest}")).expect("manifest parses"),
        }
    }

    fn only(held: &'static [Secret]) -> impl Fn(Secret) -> Result<Option<String>> {
        move |secret| Ok(held.contains(&secret).then(|| "value".to_owned()))
    }

    /// Returns each need of a project with `manifest`, which does not triage with Jev, as `NAME: reason; without`.
    fn needs_of(cfg: &DaemonConfig, manifest: &str) -> Vec<String> {
        needed_secrets(cfg, &[project(&format!("{manifest}{NO_JEV}"))])
            .into_iter()
            .map(|need| format!("{}: {}; {}", need.secret, need.reason, need.without))
            .collect()
    }

    fn only_of(prefix: &str, needs: Vec<String>) -> Vec<String> {
        needs.into_iter().filter(|need| need.starts_with(prefix)).collect()
    }

    #[test]
    fn a_github_project_needs_only_the_github_token_which_the_servitor_needs_only_for_approvals() {
        // Execute
        let operator = needs_of(&machine(""), "");
        let servitor = needs_of(&machine(SERVITOR), "");

        // Assert
        assert_eq!(
            operator,
            ["GH_TOKEN: acme/widgets is on GitHub; egregore uses the `gh` login, and agents cannot work on it if \
                 there is none"]
        );
        assert_eq!(
            servitor,
            [
                "GH_TOKEN: acme/widgets holds pull requests for your approval; you cannot approve its pull requests in the \
              window unless `gh` is logged in"
            ]
        );
    }

    #[test]
    fn a_project_on_gitlab_or_forgejo_needs_that_hosts_token_and_the_operators_once_under_either_identity() {
        for identity in ["", SERVITOR] {
            for (kind, host, name) in [("gitlab", "GitLab", "GITLAB"), ("forgejo", "Forgejo", "FORGEJO")] {
                // Setup
                let manifest = format!(
                    "[forge]\nkind = \"{kind}\"\nhost = \"https://git.example.com\"\n[tracker]\nkind = \"{kind}\"\n"
                );

                // Execute
                let needs = needs_of(&machine(identity), &manifest);

                // Assert
                let expected = [
                    format!("{name}_TOKEN: acme/widgets is on {host}; agents cannot work on it"),
                    format!(
                        "{name}_OPERATOR_TOKEN: acme/widgets holds pull requests for your approval; you cannot approve \
                         its pull requests in the window"
                    ),
                ];
                assert_eq!(needs, expected, "{identity}");
            }
        }
    }

    #[test]
    fn a_linear_tracker_and_linear_snags_need_the_secrets_of_the_identity() {
        // Setup
        let forge = "[forge]\nkind = \"gitlab\"\n";
        let tracker = format!("{forge}[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n");
        let snags = format!("{forge}[tracker]\nkind = \"gitlab\"\n{LINEAR_SNAGS}");

        // Execute
        let [tracked, tracked_as_servitor, filed, filed_as_servitor] =
            [("", &tracker), (SERVITOR, &tracker), ("", &snags), (SERVITOR, &snags)]
                .map(|(identity, manifest)| only_of("LINEAR", needs_of(&machine(identity), manifest)));

        // Assert
        assert_eq!(tracked, ["LINEAR_API_KEY: acme/widgets tracks issues in Linear; agents cannot work on it"]);
        assert_eq!(
            tracked_as_servitor,
            [
                "LINEAR_CLIENT_ID: acme/widgets tracks issues in Linear; agents cannot work on it",
                "LINEAR_CLIENT_SECRET: acme/widgets tracks issues in Linear; agents cannot work on it",
            ]
        );
        assert_eq!(filed, ["LINEAR_API_KEY: acme/widgets files snags in Linear; its agents' snags are not filed"]);
        assert_eq!(
            filed_as_servitor,
            [
                "LINEAR_CLIENT_ID: acme/widgets files snags in Linear; its agents' snags are not filed",
                "LINEAR_CLIENT_SECRET: acme/widgets files snags in Linear; its agents' snags are not filed",
            ]
        );
    }

    #[test]
    fn snags_on_github_need_the_operators_token_and_none_as_the_servitor() {
        // Setup
        let manifest = "[forge]\nkind = \"gitlab\"\n[tracker]\nkind = \"gitlab\"\n[snags]\ntarget = \"github\"\n\
                        repo = \"acme/snags\"\n";

        // Execute
        let operator = only_of("GH_", needs_of(&machine(""), manifest));
        let servitor = only_of("GH_", needs_of(&machine(SERVITOR), manifest));

        // Assert
        assert_eq!(
            operator,
            ["GH_TOKEN: acme/widgets files snags on GitHub; its agents' snags are not filed unless `gh` is logged in"]
        );
        assert_eq!(servitor, Vec::<String>::new());
    }

    #[test]
    fn a_feature_the_machine_does_not_use_needs_no_secret() {
        // Setup
        let needs = needed_secrets(&machine(""), &[project(NO_JEV)]);

        // Execute
        let warnings = unset_optional_secrets(&needs, only(&[]));

        // Assert
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn each_configured_feature_without_its_secret_is_named_in_one_warning() {
        // Setup
        let needs = needed_secrets(&machine(""), &[project(LINEAR_SNAGS)]);

        // Execute
        let warnings = unset_optional_secrets(&needs, only(&[]));

        // Assert
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings[0].starts_with(
                "acme/widgets files snags in Linear, but its agents' snags are not filed: LINEAR_API_KEY is not set"
            ),
            "{warnings:?}"
        );
        assert!(
            warnings[1]
                .starts_with("acme/widgets triages with Jev, but its triage will fail: TYPESAFE_API_KEY is not set"),
            "{warnings:?}"
        );
    }

    #[test]
    fn jevs_key_is_needed_only_for_the_triage_that_the_daemon_runs() {
        // Setup
        let linear = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n";
        let gitlab = "[tracker]\nkind = \"gitlab\"\n";
        let asks_for_the_key = |forge: &str, tracker: &str, runs: &str| {
            let manifest = format!("[forge]\nkind = \"{forge}\"\n{tracker}[review]\nruns = \"{runs}\"\n");
            let needs = needed_secrets(&machine(""), &[project(&manifest)]);
            needs.iter().any(|need| need.secret == Secret::TypesafeApiKey)
        };

        // Execute
        let review_in_ci = [asks_for_the_key("gitlab", gitlab, "ci"), asks_for_the_key("github", linear, "ci")];
        let review_in_daemon =
            [asks_for_the_key("gitlab", gitlab, "daemon"), asks_for_the_key("github", linear, "daemon")];
        let issues_at_pickup = asks_for_the_key("github", "", "ci");

        // Assert
        assert_eq!(review_in_ci, [false, false]);
        assert_eq!(review_in_daemon, [true, true]);
        assert!(issues_at_pickup, "the daemon triages the issues of a GitHub tracker");
    }

    #[test]
    fn only_a_secret_that_agents_cannot_work_without_makes_a_project_wait() {
        // Setup
        let forgejo =
            "[forge]\nkind = \"forgejo\"\nhost = \"https://git.example.com\"\n[tracker]\nkind = \"forgejo\"\n";
        let needs = needed_secrets(&machine(""), &[project(forgejo)]);
        let lacks = |missing: Secret| {
            move |secret| match secret == missing {
                true => Err(Error::Config(format!("{secret} is not set"))),
                false => Ok("value".to_owned()),
            }
        };

        // Execute
        let without_token = why_it_waits(&needs, lacks(Secret::ForgejoToken));
        let without_optional = [Secret::TypesafeApiKey, Secret::ForgejoOperatorToken]
            .map(|optional| why_it_waits(&needs, lacks(optional)));

        // Assert
        assert_eq!(without_token.as_deref(), Some("FORGEJO_TOKEN is not set"));
        assert_eq!(without_optional, [None, None]);
    }

    #[test]
    fn a_secret_that_cannot_be_read_is_a_warning_too() {
        // Setup
        let needs = needed_secrets(&machine(""), &[project(&format!("{LINEAR_SNAGS}{NO_JEV}"))]);

        // Execute
        let warnings = unset_optional_secrets(&needs, |_| Err(Error::Config("the keyring is locked".to_owned())));

        // Assert
        assert_eq!(
            warnings,
            ["acme/widgets files snags in Linear, but its agents' snags are not filed: Configuration error: the \
              keyring is locked"]
        );
    }
}
