//! Where every egregore command gets its secrets and the credentials it acts with.
//!
//! The daemon reads the secrets it needs once, when it starts, and keeps what it read. It answers other egregore
//! processes over the credential socket, so an agent's `gh`, `git`, and `egregore` commands never read a secret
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
use egregore_factory_rules::secrets::{Credential, Secret, SecretsFile};
use egregore_swarm_runtime::secrets::broker::{self, Issuer};
use egregore_swarm_runtime::secrets::{
    LockedManager, Resolved, SecretTools, Terminal, Unread, WhyUnread, from_environment, locked_managers, look_up,
    look_up_together, read_secrets_file, resolve_file, secrets_file_path,
};
use egregore_swarm_runtime::shutdown::ShutdownSignal;

use crate::github_token::require_github_token;
use crate::live_machine::Live;
use crate::needed_secrets::SecretNeed;

/// What the daemon read at startup, and the password managers it did not read. Only the daemon sets it.
static HELD: OnceLock<Resolved> = OnceLock::new();

/// Resolves the secrets the daemon starts with, once, and holds them for the rest of this process, the daemon.
///
/// Holds every literal value in the secrets file, and reads a password manager only for `needs` that the environment
/// does not set. Asks the operator before it starts one that has to be unlocked, until `shutdown` asks for a stop. A
/// password manager that fails leaves only its own secrets unset, and the returned warnings say which. One that the
/// operator skips gives no warning.
///
/// # Errors
///
/// Returns an error when the secrets file is unreadable or this process already holds its secrets.
pub(crate) fn hold_secrets(needs: &[SecretNeed], shutdown: &ShutdownSignal) -> Result<Vec<String>> {
    let tools = SecretTools { terminal: Terminal::Stdin(shutdown.clone()), ..SecretTools::default() };
    let resolved =
        secrets_file()?.map_or_else(Resolved::default, |file| resolve_needed(file, needs, is_in_environment, &tools));
    let failures = resolved.unread.iter().filter_map(Unread::failure).collect();
    HELD.set(resolved).map_err(|_held| Error::Config("this process already holds its secrets".to_owned()))?;
    Ok(failures)
}

/// Returns whether [`hold_secrets`] will ask the operator to unlock a password manager.
///
/// # Errors
///
/// Returns an error when the secrets file is unreadable.
pub(crate) fn will_ask_to_unlock(needs: &[SecretNeed]) -> Result<bool> {
    let locked = |file| locked_managers(file, &to_read(file, needs, is_in_environment), &SecretTools::default());
    Ok(secrets_file()?.is_some_and(|file| !locked(file).is_empty()))
}

fn is_in_environment(secret: Secret) -> bool {
    from_environment(secret).is_some()
}

fn resolve_needed(
    file: &SecretsFile,
    needs: &[SecretNeed],
    is_set: impl Fn(Secret) -> bool,
    tools: &SecretTools,
) -> Resolved {
    resolve_file(file, &to_read(file, needs, is_set), tools, |locked| unlock_question(locked, needs))
}

/// Returns the secrets to read from `file` at startup: each literal value, and each password manager entry that `needs`
/// names and the environment does not set.
fn to_read(file: &SecretsFile, needs: &[SecretNeed], is_set: impl Fn(Secret) -> bool) -> Vec<Secret> {
    let is_needed = |secret| needs.iter().any(|need| need.secret == secret) && !is_set(secret);
    file.entries()
        .filter(|(secret, source)| source.manager().is_none() || is_needed(*secret))
        .map(|(secret, _)| secret)
        .collect()
}

/// Returns the question that asks the operator to unlock `locked`, with a line for each of `needs` it holds a secret
/// for.
fn unlock_question(locked: &LockedManager, needs: &[SecretNeed]) -> String {
    let manager = locked.manager;
    let lines: String = needs
        .iter()
        .filter(|need| locked.secrets.contains(&need.secret))
        .map(|SecretNeed { secret, reason, without }| format!("  {secret}: {reason}. Without it, {without}.\n"))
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
    let Some(held) = HELD.get() else {
        return look_up_once(secret);
    };
    if !is_in_environment(secret)
        && let Some(value) = held.values.get(secret)
    {
        return Ok(Some(value.to_owned()));
    }
    Ok(look_up(secret, None, &SecretTools::default())?.map(|(value, _)| value))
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
            .and_then(|file| look_up_together(together, file, &SecretTools::default()))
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
    // The daemon holds its secrets only once the file has parsed.
    let Ok(Some(file)) = secrets_file() else {
        return None;
    };
    explain_unread(secret, file, &held.unread)
}

fn explain_unread(secret: Secret, file: &SecretsFile, unread: &[Unread]) -> Option<String> {
    let manager = file.source(secret)?.manager()?;
    Some(match unread.iter().find(|unread| unread.secrets.contains(&secret)).map(|unread| &unread.why) {
        Some(WhyUnread::Skipped) => {
            format!("{secret} is not set, because {manager} stayed locked. Restart egregore to unlock it.")
        }
        Some(WhyUnread::Failed(reason)) => {
            format!("{secret} is not set, because {reason}. Restart egregore to read it.")
        }
        None => format!(
            "{secret} is kept in {manager}, and nothing needed it when egregore started. Update any project checkout \
             that is behind its default branch, then restart egregore to read it."
        ),
    })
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
    use std::path::PathBuf;

    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::error::Error;
    use egregore_factory_rules::secrets::{Secret, SecretsFile};
    use egregore_swarm_runtime::secrets::{
        Keyring, OpSignIn, SecretTools, Terminal, Unread, WhyUnread, locked_managers,
    };
    use proptest::prelude::*;

    use super::{
        LocalCredentials, explain_unread, resolve_needed, served_or_local, served_or_own, to_read, unlock_question,
    };
    use crate::needed_secrets::{SecretNeed, Without};

    /// Password managers that are not installed, and no terminal to ask on.
    fn tools(session: Option<&str>) -> SecretTools {
        SecretTools {
            op: PathBuf::from("/nonexistent/op"),
            bw: PathBuf::from("/nonexistent/bw"),
            keyring: Keyring::Absent,
            session: session.map(str::to_owned),
            op_sign_in: OpSignIn::Operator,
            terminal: Terminal::Absent,
        }
    }

    fn need(secret: Secret, reason: &str, without: Without) -> SecretNeed {
        SecretNeed { secret, reason: reason.to_owned(), without }
    }

    /// Returns the questions asked at startup when the environment sets `set`.
    fn questions(file: &str, needs: &[SecretNeed], set: &[Secret], session: Option<&str>) -> Vec<String> {
        let file = SecretsFile::parse(file).expect("parses");
        let wanted = to_read(&file, needs, |secret| set.contains(&secret));
        locked_managers(&file, &wanted, &tools(session)).iter().map(|manager| unlock_question(manager, needs)).collect()
    }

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
    fn a_secret_that_nothing_needs_is_neither_asked_about_nor_read() {
        // Setup
        let text = "FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=glpat-x";
        let needs = [need(Secret::GitHubToken, "acme/widgets is on GitHub", Without::GhLoginOrNoStart)];

        // Execute
        let asked = questions(text, &needs, &[], None);
        let resolved = resolve_needed(&SecretsFile::parse(text).expect("parses"), &needs, |_| false, &tools(None));

        // Assert
        assert_eq!(asked, Vec::<String>::new());
        assert!(resolved.unread.is_empty(), "{:?}", resolved.unread);
        assert_eq!(resolved.values.get(Secret::GitLabToken), Some("glpat-x"), "a literal value is always held");
    }

    #[test]
    fn each_question_names_what_needs_the_secrets_what_fails_without_them_and_that_enter_skips() {
        // Setup
        let text = "FORGEJO_TOKEN=bw://forgejo\nRESEND_API_KEY=bw://resend\n\
                    TYPESAFE_API_KEY=op://Private/Typesafe/credential";
        let needs = [
            need(Secret::ForgejoToken, "xarillian/island-survival is on Forgejo", Without::NoStart),
            need(Secret::ResendApiKey, "[digest] has a recipient", Without::NoDigest),
            need(Secret::TypesafeApiKey, "acme/widgets triages with Jev", Without::NoTriage),
        ];

        // Execute
        let asked = questions(text, &needs, &[], None);

        // Assert
        assert_eq!(
            asked,
            [
                "1Password holds secrets that egregore needs now:\n  TYPESAFE_API_KEY: acme/widgets triages with Jev. \
                 Without it, its triage will fail.\nType y and press Enter to unlock 1Password, or press Enter to skip \
                 it:",
                "Bitwarden holds secrets that egregore needs now:\n  FORGEJO_TOKEN: xarillian/island-survival is on \
                 Forgejo. Without it, egregore does not start.\n  RESEND_API_KEY: [digest] has a recipient. Without \
                 it, no digest is emailed.\nType y and press Enter to unlock Bitwarden, or press Enter to skip it:",
            ]
        );
    }

    #[test]
    fn a_value_in_the_environment_or_an_open_bitwarden_session_asks_nothing() {
        // Setup
        let text = "FORGEJO_TOKEN=bw://forgejo";
        let needs = [need(Secret::ForgejoToken, "acme/widgets is on Forgejo", Without::NoStart)];

        // Execute
        let exported = questions(text, &needs, &[Secret::ForgejoToken], None);
        let in_session = questions(text, &needs, &[], Some("session-key"));

        // Assert
        assert_eq!(exported, Vec::<String>::new());
        assert_eq!(in_session, Vec::<String>::new());
    }

    #[test]
    fn a_secret_the_daemon_did_not_read_says_why_and_what_a_restart_does() {
        // Setup
        let file = SecretsFile::parse("FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=glpat-x").expect("parses");
        let left = |why| [Unread { secrets: vec![Secret::ForgejoToken], why }];
        let failed = WhyUnread::Failed("Bitwarden did not unlock (`bw unlock` failed)".to_owned());

        // Execute
        let explained = [
            explain_unread(Secret::ForgejoToken, &file, &left(WhyUnread::Skipped)),
            explain_unread(Secret::ForgejoToken, &file, &left(failed)),
            explain_unread(Secret::ForgejoToken, &file, &[]),
            explain_unread(Secret::GitLabToken, &file, &[]),
            explain_unread(Secret::ResendApiKey, &file, &[]),
        ];

        // Assert
        assert_eq!(
            explained.each_ref().map(Option::as_deref),
            [
                Some("FORGEJO_TOKEN is not set, because Bitwarden stayed locked. Restart egregore to unlock it."),
                Some(
                    "FORGEJO_TOKEN is not set, because Bitwarden did not unlock (`bw unlock` failed). Restart egregore \
                     to read it."
                ),
                Some(
                    "FORGEJO_TOKEN is kept in Bitwarden, and nothing needed it when egregore started. Update any \
                     project checkout that is behind its default branch, then restart egregore to read it."
                ),
                None,
                None,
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

    /// Where a generated secrets file says a secret comes from.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Kept {
        Nowhere,
        Literal,
        OnePassword,
        Bitwarden,
    }

    /// One secret's place in the file, and whether something needs it and the environment sets it.
    fn states() -> impl Strategy<Value = Vec<(Kept, bool, bool)>> {
        let kept =
            prop_oneof![Just(Kept::Nowhere), Just(Kept::Literal), Just(Kept::OnePassword), Just(Kept::Bitwarden)];
        prop::collection::vec((kept, any::<bool>(), any::<bool>()), Secret::ALL.len())
    }

    fn file_of(states: &[(Kept, bool, bool)]) -> SecretsFile {
        let lines: String = Secret::ALL
            .iter()
            .zip(states)
            .filter_map(|(secret, (kept, ..))| match kept {
                Kept::Nowhere => None,
                Kept::Literal => Some(format!("{secret}=value\n")),
                Kept::OnePassword => Some(format!("{secret}=op://vault/{secret}/key\n")),
                Kept::Bitwarden => Some(format!("{secret}=bw://{secret}\n")),
            })
            .collect();
        SecretsFile::parse(&lines).expect("parses")
    }

    proptest! {
        #[test]
        fn a_manager_is_asked_about_exactly_when_reading_would_open_it_without_a_session(
            states in states(),
            has_session in any::<bool>(),
        ) {
            // Setup
            let file = file_of(&states);
            let with = |pick: fn(&(Kept, bool, bool)) -> bool| -> Vec<Secret> {
                Secret::ALL.into_iter().zip(&states).filter(|(_, state)| pick(state)).map(|(secret, _)| secret).collect()
            };
            let (needed, set) = (with(|state| state.1), with(|state| state.2));
            let needs: Vec<SecretNeed> =
                needed.into_iter().map(|secret| need(secret, "acme/widgets", Without::NoStart)).collect();
            let is_set = |secret| set.contains(&secret);
            let tools = tools(has_session.then_some("session-key"));

            // Execute
            let locked = locked_managers(&file, &to_read(&file, &needs, is_set), &tools);
            let resolved = resolve_needed(&file, &needs, is_set, &tools);

            // Assert
            let read_from = |kept| -> Vec<Secret> {
                let states = Secret::ALL.into_iter().zip(&states);
                states.filter(|(_, state)| **state == (kept, true, false)).map(|(secret, _)| secret).collect()
            };
            let mut expected = vec![read_from(Kept::OnePassword)];
            if !has_session {
                expected.push(read_from(Kept::Bitwarden));
            }
            expected.retain(|secrets| !secrets.is_empty());
            // Without a terminal, reading stops at each question it reaches.
            let stopped_at_question: Vec<Vec<Secret>> = resolved
                .unread
                .iter()
                .filter(|unread| unread.failure().is_some_and(|failure| failure.contains("no terminal")))
                .map(|unread| unread.secrets.clone())
                .collect();
            prop_assert_eq!(locked.into_iter().map(|locked| locked.secrets).collect::<Vec<_>>(), expected.clone());
            prop_assert_eq!(stopped_at_question, expected);
        }
    }
}
