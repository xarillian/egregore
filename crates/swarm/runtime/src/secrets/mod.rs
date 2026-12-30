//! Reads the secrets Egregore needs from the environment, the secrets file, and the keyring, and serves the
//! credentials agents need from the daemon over a socket.

mod bitwarden;
pub mod broker;
mod keyring;
mod onepassword;
mod terminal;

pub use keyring::Keyring;
pub use terminal::Terminal;

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use egregore_config::secrets::{PasswordManager, Secret, SecretSource, SecretsFile};
use egregore_contracts::error::{Error, Result};
use egregore_contracts::keys::Password;

use self::terminal::Answer;
use crate::logged_command::exit_by;
use crate::xdg_path;

/// How long a password manager or the keyring may take, unless it asks the operator on this terminal.
const ANSWER_WITHIN: Duration = Duration::from_secs(60);

/// How often a wait for such a program checks whether it ended.
const END_CHECK: Duration = Duration::from_millis(20);

/// Returns the secrets file's path, `$XDG_CONFIG_HOME/egregore/secrets.env` (`~/.config/egregore/secrets.env`).
///
/// # Errors
///
/// Returns [`Error::Config`] when neither `XDG_CONFIG_HOME` nor `HOME` is set.
pub fn secrets_file_path() -> Result<PathBuf> {
    xdg_path("XDG_CONFIG_HOME", &[".config"], "secrets.env", "the secrets file")
}

/// Reads and parses the secrets file at `path`, or returns `None` when there is none.
///
/// # Errors
///
/// Returns [`Error::Config`] when the file can be read by anyone but its owner, or does not parse.
pub fn read_secrets_file(path: &Path) -> Result<Option<SecretsFile>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(Error::Config(format!(
            "{} can be read by other users; run `chmod 600 {}`",
            path.display(),
            path.display()
        )));
    }
    let text = fs::read_to_string(path)?;
    SecretsFile::parse(&text).map(Some).map_err(|err| Error::Config(format!("{}: {err}", path.display())))
}

/// Secret values held in memory. A value never prints: `Debug` shows only which secrets are held.
#[derive(Default, Clone)]
pub struct SecretValues {
    values: BTreeMap<Secret, String>,
}

impl SecretValues {
    /// Returns the value of `secret`, if held.
    #[must_use]
    pub fn get(&self, secret: Secret) -> Option<&str> {
        self.values.get(&secret).map(String::as_str)
    }

    /// Takes over every value of `read`, in place of the ones held for the same secrets.
    pub fn absorb(&mut self, read: Self) {
        self.values.extend(read.values);
    }

    /// Returns the values of the secrets that `is_wanted`.
    #[must_use]
    pub fn only(&self, is_wanted: impl Fn(Secret) -> bool) -> Self {
        let kept = self.values.iter().filter(|(secret, _)| is_wanted(**secret));
        Self { values: kept.map(|(secret, value)| (*secret, value.clone())).collect() }
    }

    fn insert(&mut self, secret: Secret, value: String) {
        self.values.insert(secret, value);
    }
}

impl fmt::Debug for SecretValues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.values.keys()).finish()
    }
}

/// The programs that read password managers and the keyring, replaceable in tests.
#[derive(Debug, Clone)]
pub struct SecretTools {
    pub op: PathBuf,
    pub bw: PathBuf,
    pub keyring: Keyring,
    /// A Bitwarden session key to read with instead of unlocking the vault, normally taken from `BW_SESSION`.
    pub session: Option<String>,
    /// How `op` signs in.
    pub op_sign_in: OpSignIn,
    /// Where [`resolve_file`] asks before it starts a password manager.
    pub terminal: Terminal,
}

/// How the 1Password CLI signs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpSignIn {
    /// The operator approves each run.
    Operator,
    /// A service account or a Connect server signs in from the environment, so `op` asks nobody.
    Unattended,
}

impl OpSignIn {
    /// Returns how `op` signs in when `var` looks up its environment variables.
    fn from_variables(var: impl Fn(&str) -> Option<OsString>) -> Self {
        let is_set = |name| var(name).is_some_and(|value| !value.is_empty());
        if ["OP_SERVICE_ACCOUNT_TOKEN", "OP_CONNECT_TOKEN"].into_iter().any(is_set) {
            Self::Unattended
        } else {
            Self::Operator
        }
    }
}

impl Default for SecretTools {
    fn default() -> Self {
        let session = std::env::var("BW_SESSION").ok().filter(|session| !session.trim().is_empty());
        Self {
            op: PathBuf::from("op"),
            bw: PathBuf::from("bw"),
            keyring: Keyring::system(),
            session,
            op_sign_in: OpSignIn::from_variables(|name| env::var_os(name)),
            terminal: Terminal::Absent,
        }
    }
}

/// Resolves `wanted` from `file`, skipping secrets the file does not name, and opens 1Password and Bitwarden at most
/// once each.
///
/// Asks `question` on the terminal of `tools` before it starts a [`LockedManager`]. A password manager that the operator
/// skips, that is missing, or that fails leaves its secrets unset and is named in [`Resolved::unread`].
#[must_use]
pub fn resolve_file(
    file: &SecretsFile,
    wanted: &[Secret],
    tools: &SecretTools,
    question: impl Fn(&LockedManager) -> String,
) -> Resolved {
    let sorted = Sorted::of(file, wanted);
    let locked = sorted.locked(tools);
    let unlock = |manager| match locked.iter().find(|locked| locked.manager == manager) {
        Some(locked) => ask_to_unlock(&tools.terminal, manager, &question(locked)),
        None => Ok(()),
    };
    let Sorted { values, one_password, bitwarden } = sorted;
    let mut resolved = Resolved { values, unread: Vec::new() };
    let read = unlock(PasswordManager::OnePassword).and_then(|()| Ok(onepassword::read_all(&tools.op, &one_password)?));
    resolved.keep(&one_password, read);
    let read = unlock(PasswordManager::Bitwarden)
        .and_then(|()| Ok(bitwarden::read_all(&tools.bw, tools.session.as_deref(), &bitwarden)?));
    resolved.keep(&bitwarden, read);
    resolved
}

/// A password manager that has to be unlocked, and the secrets wanted from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedManager {
    pub manager: PasswordManager,
    pub secrets: Vec<Secret>,
}

/// Returns the password managers that [`resolve_file`] asks to unlock before it resolves `wanted` from `file`.
#[must_use]
pub fn locked_managers(file: &SecretsFile, wanted: &[Secret], tools: &SecretTools) -> Vec<LockedManager> {
    Sorted::of(file, wanted).locked(tools)
}

fn ask_to_unlock(terminal: &Terminal, manager: PasswordManager, question: &str) -> std::result::Result<(), WhyUnread> {
    match terminal.ask(manager, question)? {
        Answer::Unlock => Ok(()),
        Answer::Skip => Err(WhyUnread::Skipped),
    }
}

/// What a password manager gave for each entry asked of it: the value, or why there is none.
type ReadEntries = Vec<(Secret, Result<String>)>;

/// Why [`unlock`] read nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnlockFailure {
    /// The password manager did not accept what the operator typed.
    Refused,
    Failed(String),
}

impl From<Error> for UnlockFailure {
    fn from(err: Error) -> Self {
        Self::Failed(err.into_reason())
    }
}

/// Unlocks `manager` with what the operator `typed` and reads those of `wanted` that `file` keeps in it. An entry that
/// the unlocked manager does not give is named in [`Resolved::unread`].
///
/// Bitwarden gets the text on its standard input and is locked again afterwards. 1Password asks the operator for an
/// approval of its own and gets no text.
///
/// # Errors
///
/// Returns [`UnlockFailure::Refused`] when Bitwarden does not accept the text, and [`UnlockFailure::Failed`] with a
/// reason that is safe to show for anything else.
pub fn unlock(
    file: &SecretsFile,
    manager: PasswordManager,
    wanted: &[Secret],
    typed: &Password,
    tools: &SecretTools,
) -> std::result::Result<Resolved, UnlockFailure> {
    let sorted = Sorted::of(file, wanted);
    let read = match manager {
        PasswordManager::OnePassword => onepassword::read_all(&tools.op, &sorted.one_password)?,
        PasswordManager::Bitwarden => bitwarden::read_all_with(&tools.bw, typed, &sorted.bitwarden)?,
    };
    let mut resolved = Resolved::default();
    resolved.take(read);
    Ok(resolved)
}

/// What the daemon resolved from the secrets file, and why any secret of a password manager is missing from it.
#[derive(Debug, Default)]
pub struct Resolved {
    pub values: SecretValues,
    /// The password managers, or the single entries of one, that were not read.
    pub unread: Vec<Unread>,
}

impl Resolved {
    fn keep(&mut self, entries: &[(Secret, &str)], read: std::result::Result<ReadEntries, WhyUnread>) {
        match read {
            Ok(read) => self.take(read),
            Err(why) => self.unread.push(Unread { secrets: secrets_of(entries), why }),
        }
    }

    /// Takes in each value of `read`. The entries that failed for the same reason become one [`Unread`].
    fn take(&mut self, read: ReadEntries) {
        let mut failed: BTreeMap<String, Vec<Secret>> = BTreeMap::new();
        for (secret, value) in read {
            match value {
                Ok(value) => self.values.insert(secret, value),
                Err(err) => failed.entry(err.into_reason()).or_default().push(secret),
            }
        }
        let unread = |(reason, secrets)| Unread { secrets, why: WhyUnread::Failed(reason) };
        self.unread.extend(failed.into_iter().map(unread));
    }
}

/// The secrets that a password manager left unset, for one reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    pub secrets: Vec<Secret>,
    pub why: WhyUnread,
}

impl Unread {
    /// Returns a line that says why the password manager failed and which secrets that left unset, or `None` when the
    /// operator skipped it.
    #[must_use]
    pub fn failure(&self) -> Option<String> {
        let WhyUnread::Failed(reason) = &self.why else {
            return None;
        };
        let names: Vec<&str> = self.secrets.iter().map(|secret| secret.name()).collect();
        Some(format!("{reason}, so {} {} not set", names.join(", "), if names.len() == 1 { "is" } else { "are" }))
    }
}

/// Why a password manager was not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhyUnread {
    /// The operator chose not to unlock it, so it never started.
    Skipped,
    /// It could not be asked for or read, for this reason.
    Failed(String),
}

impl From<Error> for WhyUnread {
    fn from(err: Error) -> Self {
        Self::Failed(err.into_reason())
    }
}

/// Resolves `wanted` from `file`, skipping secrets the file does not name.
fn resolve_from_file(file: &SecretsFile, wanted: &[Secret], tools: &SecretTools) -> Result<SecretValues> {
    let Sorted { mut values, one_password, bitwarden } = Sorted::of(file, wanted);
    for (secret, value) in onepassword::read_all(&tools.op, &one_password)? {
        values.insert(secret, value?);
    }
    for (secret, value) in bitwarden::read_all(&tools.bw, tools.session.as_deref(), &bitwarden)? {
        values.insert(secret, value?);
    }
    Ok(values)
}

/// The secrets file's entries for some secrets, split by where their values come from.
struct Sorted<'f> {
    values: SecretValues,
    one_password: Vec<(Secret, &'f str)>,
    bitwarden: Vec<(Secret, &'f str)>,
}

impl<'f> Sorted<'f> {
    fn of(file: &'f SecretsFile, wanted: &[Secret]) -> Self {
        let mut sorted = Self { values: SecretValues::default(), one_password: Vec::new(), bitwarden: Vec::new() };
        for &secret in wanted {
            match file.source(secret) {
                Some(SecretSource::Literal(value)) => sorted.values.insert(secret, value.clone()),
                Some(SecretSource::OnePassword(reference)) => sorted.one_password.push((secret, reference)),
                Some(SecretSource::Bitwarden(item)) => sorted.bitwarden.push((secret, item)),
                None => {}
            }
        }
        sorted
    }

    /// Returns the password managers that have to be unlocked. An open session unlocks Bitwarden already, and an
    /// unattended sign-in unlocks 1Password.
    fn locked(&self, tools: &SecretTools) -> Vec<LockedManager> {
        let bitwarden = if tools.session.is_none() { self.bitwarden.as_slice() } else { &[] };
        let one_password = match tools.op_sign_in {
            OpSignIn::Operator => self.one_password.as_slice(),
            OpSignIn::Unattended => &[],
        };
        [(PasswordManager::OnePassword, one_password), (PasswordManager::Bitwarden, bitwarden)]
            .into_iter()
            .filter(|(_, entries)| !entries.is_empty())
            .map(|(manager, entries)| LockedManager { manager, secrets: secrets_of(entries) })
            .collect()
    }
}

fn secrets_of(entries: &[(Secret, &str)]) -> Vec<Secret> {
    entries.iter().map(|(secret, _)| *secret).collect()
}

/// Returns `secret` from the process environment, under its name or an alias, when set to more than whitespace.
#[must_use]
pub fn from_environment(secret: Secret) -> Option<String> {
    std::iter::once(secret.name())
        .chain(secret.aliases().iter().copied())
        .find_map(|name| env::var(name).ok().map(|value| value.trim().to_owned()).filter(|value| !value.is_empty()))
}

/// Where a secret was found, safe to print.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    Environment,
    SecretsFile(&'static str),
    Keyring,
}

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Environment => f.write_str("the environment"),
            Self::SecretsFile(kind) => f.write_str(kind),
            Self::Keyring => f.write_str("the keyring"),
        }
    }
}

/// Looks one secret up the way every egregore command does: the environment, then the secrets file, then the keyring
/// entry `service egregore key <NAME>`.
///
/// # Errors
///
/// Returns an error when a password manager the secrets file names fails.
pub fn look_up(secret: Secret, file: Option<&SecretsFile>, tools: &SecretTools) -> Result<Option<(String, Found)>> {
    Ok(look_up_together(&[secret], file, tools)?.remove(&secret))
}

/// Looks `secrets` up as [`look_up`] does, opening each password manager at most once. Leaves out a secret that no
/// source holds.
///
/// # Errors
///
/// Returns an error when a password manager the secrets file names fails.
pub fn look_up_together(
    secrets: &[Secret],
    file: Option<&SecretsFile>,
    tools: &SecretTools,
) -> Result<BTreeMap<Secret, (String, Found)>> {
    let mut found: BTreeMap<Secret, (String, Found)> =
        secrets.iter().filter_map(|&secret| Some((secret, (from_environment(secret)?, Found::Environment)))).collect();
    let unset: Vec<Secret> = secrets.iter().copied().filter(|secret| !found.contains_key(secret)).collect();
    let values = file.map(|file| resolve_from_file(file, &unset, tools)).transpose()?;
    for secret in unset {
        let entry = match file.and_then(|file| file.source(secret)) {
            Some(source) => values
                .as_ref()
                .and_then(|values| values.get(secret))
                .map(|value| (value.to_owned(), Found::SecretsFile(source.kind()))),
            None => tools.keyring.lookup(secret.name()).map(|value| (value, Found::Keyring)),
        };
        found.extend(entry.map(|entry| (secret, entry)));
    }
    Ok(found)
}

/// Runs `command`, which starts `program`, with `typed` as its whole standard input, and captures what it prints. Stops
/// it after [`ANSWER_WITHIN`]. `purpose` names what the run is for in any error.
fn output_within(command: &mut Command, program: &Path, purpose: &str, typed: &str) -> Result<Output> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|err| launch_error(err, program, purpose))?;
    if let Some(mut stdin) = child.stdin.take()
        && let Err(err) = stdin.write_all(typed.as_bytes())
        // A program that ends without reading its input says why in its output.
        && err.kind() != ErrorKind::BrokenPipe
    {
        child.kill()?;
        child.wait()?;
        return Err(err.into());
    }
    if exit_by(&mut child, Instant::now() + ANSWER_WITHIN, END_CHECK)?.is_none() {
        child.kill()?;
        child.wait()?;
        return Err(Error::Config(format!("{purpose}, but `{}` did not answer in a minute", program.display())));
    }
    Ok(child.wait_with_output()?)
}

/// Runs `command`, which starts `program`, returning its standard output without the final newline. `purpose` names what
/// the run is for in any error.
fn run_for_output(command: &mut Command, program: &Path, purpose: &str) -> Result<String> {
    printed(&output_within(command, program, purpose, "")?, program, purpose)
}

/// Returns what `program` printed without the final newline, or what it said on standard error when it failed.
fn printed(output: &Output, program: &Path, purpose: &str) -> Result<String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Config(format!("{purpose} failed: `{}` said: {}", program.display(), stderr.trim())));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end_matches(['\r', '\n']).to_owned())
}

/// Explains a program that could not start: named as not installed when it is missing, otherwise the I/O error.
fn launch_error(err: io::Error, program: &Path, purpose: &str) -> Error {
    if err.kind() == ErrorKind::NotFound {
        return Error::Config(format!("{purpose}, but `{}` is not installed", program.display()));
    }
    Error::Io(err)
}

#[cfg(test)]
mod tests;
