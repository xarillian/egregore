//! Where every egregore command gets its secrets and the credentials it acts with.
//!
//! The daemon reads the secrets it needs when it starts, keeps what it read, and takes in a changed key while it runs.
//! It answers other egregore processes over the credential socket, so an agent's `gh`, `git`, and `egregore` commands never read a secret
//! themselves. A process that gets no credential from a daemon, such as a command the operator runs before one starts,
//! reads what it needs itself.

use std::collections::BTreeMap;
use std::slice;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use egregore_factory_forge::github::{GitHubAppTokenProvider, GitHubAuth};
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_rules::config::LinearStates;
use egregore_factory_rules::daemon::{DaemonConfig, Identity};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::secrets::{Credential, PasswordManager, Secret, SecretsFile};
use egregore_swarm_runtime::secrets::broker::{self, Issuer};
use egregore_swarm_runtime::secrets::{
    LockedManager, SecretTools, WhyUnread, from_environment, look_up_together, read_secrets_file, secrets_file_path,
};

use crate::github_token::require_github_token;
use crate::held_secrets::HeldSecrets;
use crate::live_machine::Live;
use crate::needed_secrets::SecretNeed;

/// The secrets of this process, the daemon. Only the daemon sets it.
static HELD: OnceLock<Arc<HeldSecrets>> = OnceLock::new();

/// Makes this process the daemon that holds the machine's secrets, and holds every value written in the secrets file.
/// Reads no password manager yet.
///
/// # Errors
///
/// Returns an error when the secrets file is unreadable or this process already holds its secrets.
pub(crate) fn hold_secrets() -> Result<Arc<HeldSecrets>> {
    let held = Arc::new(HeldSecrets::open(secrets_file_path()?, SecretTools::default(), Box::new(from_environment))?);
    HELD.set(Arc::clone(&held)).map_err(|_held| Error::Config("this process already holds its secrets".to_owned()))?;
    Ok(held)
}

/// Returns the revision of the daemon's keys, which grows with every change. Outside the daemon, no key changes.
pub(crate) fn keys_revision() -> u64 {
    HELD.get().map_or(0, |held| held.revision())
}

/// Returns the question that asks the operator to unlock `locked`, with a line for each of `needs` it holds a secret
/// for.
pub(crate) fn unlock_question(locked: &LockedManager, needs: &[SecretNeed]) -> String {
    let manager = locked.manager;
    let lines: String = needs
        .iter()
        .filter(|need| locked.secrets.contains(&need.secret))
        .map(|SecretNeed { secret, reason, without, .. }| format!("  {secret}: {reason}. Without it, {without}.\n"))
        .collect();
    format!(
        "{manager} holds secrets that egregore needs now:\n{lines}Type y and press Enter to unlock {manager}, or press Enter \
         to skip it:"
    )
}

/// Returns `secret`: the environment first, then what the daemon holds or the secrets file, then the keyring.
///
/// # Errors
///
/// Returns an error when the secrets file is unreadable or a password manager it names fails.
pub(crate) fn secret(secret: Secret) -> Result<Option<String>> {
    HELD.get().map_or_else(|| look_up_once(secret), |held| Ok(held.value(secret)))
}

/// Looks `secret` up in this process's own sources, at most once per process, failure included. A project whose forge
/// and tracker take the same token then unlocks a password manager once.
fn look_up_once(secret: Secret) -> Result<Option<String>> {
    static FOUND: Mutex<BTreeMap<Secret, std::result::Result<Option<String>, String>>> = Mutex::new(BTreeMap::new());
    let mut found = FOUND.lock().unwrap_or_else(PoisonError::into_inner);
    if !found.contains_key(&secret) {
        // The servitor authenticates to Linear with two secrets. Read both while their password manager is open.
        let pair = linear_secrets(Identity::Servitor);
        let together = if pair.contains(&secret) { pair } else { slice::from_ref(&secret) };
        let read = secrets_file()
            .and_then(|file| look_up_together(together, file.as_deref(), &SecretTools::default()))
            .map_err(Error::into_reason);
        found.extend(together.iter().map(|secret| {
            let value = read.as_ref().map(|read| read.get(secret).map(|(value, _)| value.clone()));
            (*secret, value.map_err(Clone::clone))
        }));
    }
    found.get(&secret).cloned().unwrap_or(Ok(None)).map_err(Error::Config)
}

/// Returns the secrets that `identity` authenticates to GitHub with. The servitor acts through its GitHub App instead.
pub(crate) const fn github_secrets(identity: Identity) -> &'static [Secret] {
    match identity {
        Identity::Operator => &[Secret::GitHubToken],
        Identity::Servitor => &[],
    }
}

/// Returns the secrets that `identity` authenticates to Linear with.
pub(crate) const fn linear_secrets(identity: Identity) -> &'static [Secret] {
    match identity {
        Identity::Operator => &[Secret::LinearApiKey],
        Identity::Servitor => &[Secret::LinearClientId, Secret::LinearClientSecret],
    }
}

/// Returns `secret`, or an error telling the operator where to put it.
///
/// # Errors
///
/// Returns [`Error::Config`] when no source holds the secret.
pub(crate) fn require_secret(secret: Secret) -> Result<String> {
    self::secret(secret)?.ok_or_else(|| Error::Config(missing_secret(secret)))
}

/// Returns the key that a project needs, or an error telling the operator where to put it. The operator's `gh` login
/// stands in for a GitHub token.
///
/// # Errors
///
/// Returns [`Error::Config`] when no source holds the key.
pub(crate) fn require_key(secret: Secret) -> Result<String> {
    if secret == Secret::GitHubToken { require_github_token() } else { require_secret(secret) }
}

/// Explains why `secret` is missing: the daemon did not read it, or it is nowhere that egregore looks.
pub(crate) fn missing_secret(secret: Secret) -> String {
    why_unread(secret).unwrap_or_else(|| {
        format!(
            "{secret} is not set: add it to ~/.config/egregore/secrets.env, export it, or store it in the keyring \
             (service `egregore`, key `{secret}`)"
        )
    })
}

/// Returns why the daemon did not read `secret` from the password manager that keeps it, and what to do about it.
/// Returns `None` outside the daemon, and for a secret that no password manager keeps.
pub(crate) fn why_unread(secret: Secret) -> Option<String> {
    let held = HELD.get()?;
    let manager = held.file()?.source(secret)?.manager()?;
    Some(explain_unread(secret, manager, held.why_unread(secret)))
}

fn explain_unread(secret: Secret, manager: PasswordManager, why: Option<WhyUnread>) -> String {
    let why = match why {
        Some(WhyUnread::Skipped) => format!("{secret} is not set, because {manager} stayed locked"),
        Some(WhyUnread::Failed(reason)) => format!("{secret} is not set, because {reason}"),
        None => format!("{secret} is kept in {manager}, and egregore has not read it"),
    };
    format!("{why}. Unlock {manager} in Config, under Keys, or restart egregore.")
}

/// Returns the parsed secrets file, or `None` when there is none. The daemon returns the one it holds, and any other
/// process reads the file once.
pub(crate) fn secrets_file() -> Result<Option<Arc<SecretsFile>>> {
    static FILE: OnceLock<std::result::Result<Option<Arc<SecretsFile>>, String>> = OnceLock::new();
    if let Some(held) = HELD.get() {
        return Ok(held.file());
    }
    let read = || secrets_file_path().and_then(|path| read_secrets_file(&path)).map(|file| file.map(Arc::new));
    FILE.get_or_init(|| read().map_err(|err| err.to_string())).clone().map_err(Error::Config)
}

/// Returns how this process authenticates to GitHub: the daemon's credential when one is serving, otherwise this
/// machine's own secrets for its identity.
///
/// # Errors
///
/// Returns an error when neither the daemon nor this machine's secrets give a credential for its identity.
pub(crate) fn github_auth(machine: Option<&DaemonConfig>) -> Result<GitHubAuth> {
    let served = from_daemon(Credential::GitHub).map(|token| token.map(GitHubAuth::Static));
    served_or_local(served, machine, LocalCredentials::github_auth)
}

/// Returns how this process authenticates to Linear, as [`github_auth`] does for GitHub.
///
/// # Errors
///
/// Returns an error when neither the daemon nor this machine's secrets give a credential for its identity.
pub(crate) fn linear_auth(machine: Option<&DaemonConfig>) -> Result<LinearAuth> {
    let served = from_daemon(Credential::Linear).map(|header| header.map(LinearAuth::Header));
    served_or_local(served, machine, LocalCredentials::linear_auth)
}

/// Returns the GitLab token this process uses, as [`github_auth`] does for GitHub.
///
/// # Errors
///
/// Returns an error when neither the daemon nor this machine's secrets give a GitLab token.
pub(crate) fn gitlab_token() -> Result<String> {
    served_or_own(from_daemon(Credential::GitLab), || require_secret(Secret::GitLabToken))
}

/// Returns the Forgejo token this process uses, as [`gitlab_token`] does for GitLab.
///
/// # Errors
///
/// Returns an error when neither the daemon nor this machine's secrets give a Forgejo token.
pub(crate) fn forgejo_token() -> Result<String> {
    served_or_own(from_daemon(Credential::Forgejo), || require_secret(Secret::ForgejoToken))
}

/// Returns `credential` as an agent's tool receives it: from the daemon when it can make one, otherwise made here.
///
/// # Errors
///
/// Returns an error when the credential cannot be made.
pub(crate) fn credential(credential: Credential, machine: Option<&DaemonConfig>) -> Result<String> {
    let issue = |local: &LocalCredentials| local.issue(credential);
    match from_daemon(credential) {
        Ok(None) => {
            LocalCredentials::for_machine(machine).and_then(|local| issue(&local)).map_err(|err| without_daemon(&err))
        }
        served => served_or_local(served, machine, issue),
    }
}

/// Returns what the daemon `served`, or else what `make` makes as the identity of `machine`. Keeps the daemon's refusal
/// when no machine config is readable, since the daemon may act as an identity that this process cannot tell.
///
/// # Errors
///
/// Returns the daemon's error without a `machine`, and otherwise the errors of [`served_or_own`].
fn served_or_local<T>(
    served: Result<Option<T>>,
    machine: Option<&DaemonConfig>,
    make: impl FnOnce(&LocalCredentials) -> Result<T>,
) -> Result<T> {
    match (served, machine) {
        (Err(refused), None) => Err(refused),
        (served, machine) => served_or_own(served, || make(&LocalCredentials::for_machine(machine)?)),
    }
}

/// Returns what the daemon `served`, or else what `own` makes from this process's secrets. The daemon reads only the
/// secrets that its projects need, so it refuses a credential that another project on this machine uses.
///
/// # Errors
///
/// Returns the error of `own`, after the daemon's reason when it refused.
fn served_or_own<T>(served: Result<Option<T>>, own: impl FnOnce() -> Result<T>) -> Result<T> {
    match served {
        Ok(Some(credential)) => Ok(credential),
        Ok(None) => own(),
        Err(refused) => own().map_err(|err| {
            let (refused, err) = (refused.into_reason(), err.into_reason());
            Error::Config(format!("{refused}. This process has no credential of its own either: {err}"))
        }),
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
    use egregore_factory_rules::daemon::{DaemonConfig, Identity};
    use egregore_factory_rules::error::Error;
    use egregore_factory_rules::ports::RepoId;
    use egregore_factory_rules::secrets::{Credential, PasswordManager, Secret};
    use egregore_swarm_runtime::secrets::{LockedManager, WhyUnread};

    use super::{LocalCredentials, explain_unread, served_or_local, served_or_own, unlock_question};
    use crate::needed_secrets::{SecretNeed, Without};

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
    fn a_servitors_agent_gets_the_token_of_the_app_or_none_but_never_the_operators() {
        // Setup
        let servitor = LocalCredentials { identity: Identity::Servitor, github_app: None };

        // Execute
        let issued = servitor.issue(Credential::GitHub);

        // Assert
        assert_eq!(issued.expect_err("no app").to_string(), super::no_github_app().to_string());
    }

    #[test]
    fn the_question_names_what_needs_the_secrets_what_fails_without_them_and_that_enter_skips() {
        // Setup
        let need = |secret, repo, why, without| SecretNeed {
            secret,
            project: RepoId::parse(repo).expect("repo"),
            reason: format!("{repo} {why}"),
            without,
        };
        let needs = [
            need(Secret::ForgejoToken, "xarillian/island-survival", "is on Forgejo", Without::NoAgents),
            need(Secret::LinearApiKey, "acme/widgets", "files snags in Linear", Without::NoSnags),
            need(Secret::TypesafeApiKey, "acme/widgets", "triages with Jev", Without::NoTriage),
        ];
        let secrets = vec![Secret::ForgejoToken, Secret::LinearApiKey];

        // Execute
        let asked = unlock_question(&LockedManager { manager: PasswordManager::Bitwarden, secrets }, &needs);

        // Assert
        assert_eq!(
            asked,
            "Bitwarden holds secrets that egregore needs now:\n  FORGEJO_TOKEN: xarillian/island-survival is on \
             Forgejo. Without it, agents cannot work on it.\n  LINEAR_API_KEY: acme/widgets files snags in Linear. \
             Without it, its agents' snags are not filed.\nType y and press Enter to unlock Bitwarden, or press Enter \
             to skip it:"
        );
    }

    #[test]
    fn a_secret_the_daemon_did_not_read_says_why_and_where_to_unlock_it() {
        // Setup
        let failed = WhyUnread::Failed("Bitwarden did not unlock (`bw unlock` failed)".to_owned());

        // Execute
        let explained = [Some(WhyUnread::Skipped), Some(failed), None]
            .map(|why| explain_unread(Secret::ForgejoToken, PasswordManager::Bitwarden, why));

        // Assert
        let unlock = "Unlock Bitwarden in Config, under Keys, or restart egregore.";
        assert_eq!(
            explained,
            [
                format!("FORGEJO_TOKEN is not set, because Bitwarden stayed locked. {unlock}"),
                format!("FORGEJO_TOKEN is not set, because Bitwarden did not unlock (`bw unlock` failed). {unlock}"),
                format!("FORGEJO_TOKEN is kept in Bitwarden, and egregore has not read it. {unlock}"),
            ]
        );
    }

    #[test]
    fn a_credential_that_neither_the_daemon_nor_this_process_can_make_gives_both_reasons() {
        // Setup
        let refused = || Err::<Option<String>, _>(Error::Config("the daemon refused".to_owned()));

        // Execute
        let made = served_or_own(refused(), || Ok("own".to_owned()));
        let neither = served_or_own(refused(), || Err(Error::Config("FORGEJO_TOKEN is not set".to_owned())));

        // Assert
        assert_eq!(made.expect("made here"), "own");
        assert_eq!(
            neither.expect_err("neither").to_string(),
            "Configuration error: the daemon refused. This process has no credential of its own either: \
             FORGEJO_TOKEN is not set"
        );
    }

    #[test]
    fn a_refused_credential_is_not_made_as_a_guessed_identity_when_no_machine_config_is_readable() {
        // Setup
        let refused = Err::<Option<String>, _>(Error::Config("the daemon refused".to_owned()));

        // Execute
        let made = served_or_local(refused, None, |_| Ok("the operator's own".to_owned()));

        // Assert
        assert_eq!(made.expect_err("refused").to_string(), "Configuration error: the daemon refused");
    }
}
