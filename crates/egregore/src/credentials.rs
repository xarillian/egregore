//! Where every egregore command gets its secrets and the credentials it acts with.
//!
//! The daemon reads the secrets file once, when it starts, and keeps what it read. It answers other egregore processes
//! over the credential socket, so an agent's `gh`, `git`, and `egregore` commands never read a secret themselves. A
//! process with no daemon to ask, such as a command the operator runs before one starts, reads what it needs itself.

use std::sync::{Arc, OnceLock};

use egregore_factory_forge::github::{GitHubAppTokenProvider, GitHubAuth};
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_rules::config::LinearStates;
use egregore_factory_rules::daemon::{DaemonConfig, Identity};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::secrets::{Credential, Secret, SecretSource, SecretsFile};
use egregore_swarm_runtime::secrets::broker::{self, Issuer};
use egregore_swarm_runtime::secrets::{
    Resolved, SecretTools, SecretValues, look_up, read_secrets_file, resolve_file, secrets_file_path,
};

use crate::github_token::require_github_token;
use crate::live_machine::Live;

/// The secrets the daemon read at startup. Only the daemon sets it.
static HELD: OnceLock<SecretValues> = OnceLock::new();

/// Resolves every secret the secrets file names, once, and holds them for the rest of this process, the daemon.
///
/// A password manager that fails leaves only its own secrets unset, and the returned warnings say which.
///
/// # Errors
///
/// Returns an error when the secrets file is unreadable or this process already holds its secrets.
pub(crate) fn hold_secrets() -> Result<Vec<String>> {
    let resolved = match secrets_file()? {
        Some(file) => resolve_file(file, &SecretTools::default()),
        None => Resolved { values: SecretValues::default(), unread: Vec::new() },
    };
    HELD.set(resolved.values).map_err(|_held| Error::Config("this process already holds its secrets".to_owned()))?;
    Ok(resolved.unread)
}

/// Returns one line for each password manager that will ask for a password while the daemon reads its secrets, as
/// `Unlock Bitwarden to read FORGEJO_TOKEN.`
///
/// # Errors
///
/// Returns an error when the secrets file is unreadable.
pub(crate) fn unlock_prompts() -> Result<Vec<String>> {
    Ok(secrets_file()?.map(|file| prompts_for(file, &SecretTools::default())).unwrap_or_default())
}

fn prompts_for(file: &SecretsFile, tools: &SecretTools) -> Vec<String> {
    let mut one_password = Vec::new();
    let mut bitwarden = Vec::new();
    for (secret, source) in file.entries() {
        match source {
            SecretSource::OnePassword(_) => one_password.push(secret.name()),
            SecretSource::Bitwarden(_) if tools.session.is_none() => bitwarden.push(secret.name()),
            SecretSource::Bitwarden(_) | SecretSource::Literal(_) => {}
        }
    }
    [("1Password", one_password), ("Bitwarden", bitwarden)]
        .into_iter()
        .filter(|(_, secrets)| !secrets.is_empty())
        .map(|(manager, secrets)| format!("Unlock {manager} to read {}.", secrets.join(", ")))
        .collect()
}

/// Returns `secret`: the environment first, then what the daemon holds or the secrets file, then the keyring.
///
/// # Errors
///
/// Returns an error when the secrets file is unreadable or a password manager it names fails.
pub(crate) fn secret(secret: Secret) -> Result<Option<String>> {
    let tools = SecretTools::default();
    let Some(held) = HELD.get() else {
        return Ok(look_up(secret, secrets_file()?, &tools)?.map(|(value, _)| value));
    };
    let from_environment = egregore_swarm_runtime::secrets::from_environment(secret);
    if from_environment.is_none()
        && let Some(value) = held.get(secret)
    {
        return Ok(Some(value.to_owned()));
    }
    Ok(look_up(secret, None, &tools)?.map(|(value, _)| value))
}

/// Returns `secret`, or an error telling the operator where to put it.
///
/// # Errors
///
/// Returns [`Error::Config`] when no source holds the secret.
pub(crate) fn require_secret(secret: Secret) -> Result<String> {
    self::secret(secret)?.ok_or_else(|| Error::Config(missing_secret(secret)))
}

/// Explains where egregore looks for `secret`.
pub(crate) fn missing_secret(secret: Secret) -> String {
    format!(
        "{secret} is not set: add it to ~/.config/egregore/secrets.env, export it, or store it in the keyring (service \
         `egregore`, key `{secret}`)"
    )
}

/// Returns the parsed secrets file, read once per process, or `None` when there is none.
pub(crate) fn secrets_file() -> Result<Option<&'static SecretsFile>> {
    static FILE: OnceLock<std::result::Result<Option<SecretsFile>, String>> = OnceLock::new();
    FILE.get_or_init(|| secrets_file_path().and_then(|path| read_secrets_file(&path)).map_err(|err| err.to_string()))
        .as_ref()
        .map(Option::as_ref)
        .map_err(|reason| Error::Config(reason.clone()))
}

/// Returns how this process authenticates to GitHub: the daemon's credential when one is serving, otherwise this
/// machine's own secrets for its identity.
///
/// # Errors
///
/// Returns an error when the daemon cannot make the credential, or this machine has no credential for its identity.
pub(crate) fn github_auth(machine: Option<&DaemonConfig>) -> Result<GitHubAuth> {
    if let Some(token) = from_daemon(Credential::GitHub)? {
        return Ok(GitHubAuth::Static(token));
    }
    LocalCredentials::for_machine(machine)?.github_auth()
}

/// Returns how this process authenticates to Linear, as [`github_auth`] does for GitHub.
///
/// # Errors
///
/// Returns an error when the daemon cannot make the credential, or this machine has no credential for its identity.
pub(crate) fn linear_auth(machine: Option<&DaemonConfig>) -> Result<LinearAuth> {
    if let Some(header) = from_daemon(Credential::Linear)? {
        return Ok(LinearAuth::Header(header));
    }
    LocalCredentials::for_machine(machine)?.linear_auth()
}

/// Returns the GitLab token this process uses, as [`github_auth`] does for GitHub.
///
/// # Errors
///
/// Returns an error when the daemon cannot make the credential, or no GitLab token is set.
pub(crate) fn gitlab_token() -> Result<String> {
    match from_daemon(Credential::GitLab)? {
        Some(token) => Ok(token),
        None => require_secret(Secret::GitLabToken),
    }
}

/// Returns the Forgejo token this process uses, as [`gitlab_token`] does for GitLab.
///
/// # Errors
///
/// Returns an error when the daemon cannot make the credential, or no Forgejo token is set.
pub(crate) fn forgejo_token() -> Result<String> {
    match from_daemon(Credential::Forgejo)? {
        Some(token) => Ok(token),
        None => require_secret(Secret::ForgejoToken),
    }
}

/// Returns `credential` as an agent's tool receives it: from the daemon when one is serving, otherwise made here.
///
/// # Errors
///
/// Returns an error when the credential cannot be made.
pub(crate) fn credential(credential: Credential, machine: Option<&DaemonConfig>) -> Result<String> {
    match from_daemon(credential)? {
        Some(value) => Ok(value),
        None => LocalCredentials::for_machine(machine)
            .and_then(|local| local.issue(credential))
            .map_err(|err| without_daemon(&err)),
    }
}

/// Says that no daemon was there to ask, since a sandboxed agent cannot read the secrets that `err` asks for.
fn without_daemon(err: &Error) -> Error {
    Error::Config(format!("no daemon answers on the credential socket, and this process has no credential: {err}"))
}

/// Serves agents' credentials from this daemon until the returned value drops, making each from the credentials in
/// force when an agent asks.
///
/// # Errors
///
/// Returns an error when another daemon already serves, or the socket cannot be made private.
pub(crate) fn serve_credentials(
    local: Live<LocalCredentials>,
    startup: &broker::Startup<'_>,
) -> Result<broker::Serving> {
    let issuer: Issuer = Box::new(move |credential| local.current().issue(credential));
    broker::serve(&broker::socket_path()?, issuer, startup)
}

/// Returns which build the daemon serving on this machine runs, or `None` when no daemon is serving.
pub(crate) fn daemon_build() -> Result<Option<broker::DaemonBuild>> {
    broker::daemon_build(&broker::socket_path()?)
}

/// Returns whether a daemon is serving credentials on this machine.
pub(crate) fn daemon_is_serving() -> Result<bool> {
    Ok(broker::is_serving(&broker::socket_path()?))
}

/// Asks the daemon for `credential`, unless this process is the daemon or no daemon is serving.
fn from_daemon(credential: Credential) -> Result<Option<String>> {
    if HELD.get().is_some() {
        return Ok(None);
    }
    broker::request(&broker::socket_path()?, credential)
}

/// Credentials made from this machine's secrets for the identity it acts as.
pub(crate) struct LocalCredentials {
    identity: Identity,
    github_app: Option<ServitorApp>,
}

/// The two tokens the servitor's GitHub App gives out.
struct ServitorApp {
    /// What egregore itself acts with.
    own: Arc<GitHubAppTokenProvider>,
    /// What agents act with, which cannot post a commit status.
    agents: GitHubAppTokenProvider,
}

impl LocalCredentials {
    /// Reads the identity and `[github_app]` of `machine`. A machine with no config acts as the operator.
    ///
    /// # Errors
    ///
    /// Returns an error when the servitor's GitHub App key cannot be read.
    pub(crate) fn for_machine(machine: Option<&DaemonConfig>) -> Result<Self> {
        let identity = machine.map_or(Identity::Operator, DaemonConfig::identity);
        let github_app = match (identity, machine.and_then(|cfg| cfg.github_app.as_ref())) {
            (Identity::Servitor, Some(app)) => Some(ServitorApp {
                own: Arc::new(GitHubAppTokenProvider::from_config(app)?),
                agents: GitHubAppTokenProvider::from_config(app)?.for_agents(),
            }),
            _ => None,
        };
        Ok(Self { identity, github_app })
    }

    /// Returns how to authenticate to GitHub: the servitor's App, or the operator's own token.
    pub(crate) fn github_auth(&self) -> Result<GitHubAuth> {
        match (self.identity, &self.github_app) {
            (Identity::Servitor, Some(app)) => Ok(GitHubAuth::App(Arc::clone(&app.own))),
            (Identity::Servitor, None) => Err(no_github_app()),
            (Identity::Operator, _) => Ok(GitHubAuth::Static(require_github_token()?)),
        }
    }

    /// Returns how to authenticate to Linear: the servitor's OAuth app, or the operator's personal API key.
    pub(crate) fn linear_auth(&self) -> Result<LinearAuth> {
        match self.identity {
            Identity::Servitor => Ok(LinearAuth::oauth(
                require_secret(Secret::LinearClientId)?,
                require_secret(Secret::LinearClientSecret)?,
            )),
            Identity::Operator => Ok(LinearAuth::ApiKey(require_secret(Secret::LinearApiKey)?)),
        }
    }

    /// Makes `credential` as the daemon hands it to agents: a GitHub token, Linear's `Authorization` header value, or
    /// the GitLab token.
    pub(crate) fn issue(&self, credential: Credential) -> Result<String> {
        match credential {
            Credential::GitHub => match (self.identity, &self.github_app) {
                (Identity::Servitor, Some(app)) => app.agents.token(),
                (Identity::Servitor, None) => Err(no_github_app()),
                (Identity::Operator, _) => require_github_token(),
            },
            Credential::Linear => {
                LinearAdapter::new(self.linear_auth()?, LinearStates::default()).authorization_header()
            }
            Credential::GitLab => require_secret(Secret::GitLabToken),
            Credential::Forgejo => require_secret(Secret::ForgejoToken),
        }
    }
}

fn no_github_app() -> Error {
    Error::Config(
        "identity = \"servitor\" acts on GitHub as a GitHub App; add [github_app] to ~/.config/egregore/config.toml"
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::secrets::SecretsFile;
    use egregore_swarm_runtime::secrets::{Keyring, SecretTools};

    use super::{LocalCredentials, prompts_for};

    fn tools(session: Option<&str>) -> SecretTools {
        SecretTools {
            op: PathBuf::from("op"),
            bw: PathBuf::from("bw"),
            keyring: Keyring::Absent,
            session: session.map(str::to_owned),
        }
    }

    const FILE: &str = "TYPESAFE_API_KEY=op://Private/Typesafe/credential\nRESEND_API_KEY=bw://resend\n\
                        FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=glpat-x";

    #[test]
    fn only_the_servitor_needs_the_key_of_the_github_app() {
        // Setup
        let app = "[github_app]\napp_id = 1\ninstallation_id = 2\nprivate_key_path = \"/no/such/app.pem\"\n";
        let machine = |text: &str| DaemonConfig::parse(text).expect("machine config");

        // Execute
        let servitor = LocalCredentials::for_machine(Some(&machine(app)));
        let operator = LocalCredentials::for_machine(Some(&machine(&format!("identity = \"operator\"\n{app}"))));

        // Assert
        assert!(servitor.is_err_and(|err| err.to_string().contains("/no/such/app.pem")));
        assert!(operator.is_ok());
    }

    #[test]
    fn each_password_manager_that_will_ask_gets_one_line_naming_its_secrets() {
        // Setup
        let file = SecretsFile::parse(FILE).expect("parses");

        // Execute
        let prompts = prompts_for(&file, &tools(None));

        // Assert
        assert_eq!(
            prompts,
            ["Unlock 1Password to read TYPESAFE_API_KEY.", "Unlock Bitwarden to read RESEND_API_KEY, FORGEJO_TOKEN."]
        );
    }

    #[test]
    fn a_bitwarden_session_already_open_asks_nothing() {
        // Setup
        let file = SecretsFile::parse("RESEND_API_KEY=bw://resend\nGITLAB_TOKEN=glpat-x").expect("parses");

        // Execute
        let prompts = prompts_for(&file, &tools(Some("session-key")));

        // Assert
        assert_eq!(prompts, Vec::<String>::new());
    }
}
