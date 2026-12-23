//! Reads the secrets Egregore needs from the environment, the secrets file, and the keyring, and serves the
//! credentials agents need from the daemon over a socket.

mod bitwarden;
pub mod broker;
mod keyring;
mod onepassword;

pub use keyring::Keyring;

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use egregore_config::secrets::{Secret, SecretSource, SecretsFile};
use egregore_contracts::error::{Error, Result};

use crate::xdg_path;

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

    fn insert(&mut self, secret: Secret, value: String) {
        self.values.insert(secret, value);
    }

    fn extend(&mut self, read: Vec<(Secret, String)>) {
        self.values.extend(read);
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
}

impl Default for SecretTools {
    fn default() -> Self {
        let session = std::env::var("BW_SESSION").ok().filter(|session| !session.trim().is_empty());
        Self { op: PathBuf::from("op"), bw: PathBuf::from("bw"), keyring: Keyring::System, session }
    }
}

/// Resolves every secret `file` names, asking 1Password and Bitwarden at most once each. A password manager that is
/// missing, refuses, or returns no value leaves its secrets unset and is named in [`Resolved::unread`].
#[must_use]
pub fn resolve_file(file: &SecretsFile, tools: &SecretTools) -> Resolved {
    let wanted: Vec<Secret> = file.entries().map(|(secret, _)| secret).collect();
    let Sorted { mut values, one_password, bitwarden } = Sorted::of(file, &wanted);
    let mut unread = Vec::new();
    match onepassword::read_all(&tools.op, &one_password) {
        Ok(read) => values.extend(read),
        Err(err) => unread.push(left_unset(&err, &one_password)),
    }
    match bitwarden::read_all(&tools.bw, tools.session.as_deref(), &bitwarden) {
        Ok(read) => values.extend(read),
        Err(err) => unread.push(left_unset(&err, &bitwarden)),
    }
    Resolved { values, unread }
}

/// What the daemon resolved from the secrets file, and why any password manager's secrets are missing from it.
#[derive(Debug)]
pub struct Resolved {
    pub values: SecretValues,
    /// One line per password manager that failed, naming the secrets it left unset.
    pub unread: Vec<String>,
}

/// Resolves `wanted` from `file`, skipping secrets the file does not name.
fn resolve_from_file(file: &SecretsFile, wanted: &[Secret], tools: &SecretTools) -> Result<SecretValues> {
    let Sorted { mut values, one_password, bitwarden } = Sorted::of(file, wanted);
    values.extend(onepassword::read_all(&tools.op, &one_password)?);
    values.extend(bitwarden::read_all(&tools.bw, tools.session.as_deref(), &bitwarden)?);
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
}

fn left_unset(err: &Error, entries: &[(Secret, &str)]) -> String {
    let names: Vec<&str> = entries.iter().map(|(secret, _)| secret.name()).collect();
    format!("{err}, so {} {} not set", names.join(", "), if names.len() == 1 { "is" } else { "are" })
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
/// Returns an error when the secrets file is unreadable or a password manager it names fails.
pub fn look_up(secret: Secret, file: Option<&SecretsFile>, tools: &SecretTools) -> Result<Option<(String, Found)>> {
    if let Some(value) = from_environment(secret) {
        return Ok(Some((value, Found::Environment)));
    }
    if let Some(file) = file
        && let Some(source) = file.source(secret)
    {
        let values = resolve_from_file(file, &[secret], tools)?;
        return Ok(values.get(secret).map(|value| (value.to_owned(), Found::SecretsFile(source.kind()))));
    }
    Ok(tools.keyring.lookup(secret.name()).map(|value| (value, Found::Keyring)))
}

/// Runs `command`, which starts `program`, returning its standard output without the final newline. `purpose` names what
/// the run is for in any error.
fn run_for_output(command: &mut std::process::Command, program: &Path, purpose: &str) -> Result<String> {
    let output = command.output().map_err(|err| launch_error(err, program, purpose))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Config(format!("{purpose} failed: `{}` said: {}", program.display(), stderr.trim())));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end_matches(['\r', '\n']).to_owned())
}

/// Explains a program that could not start: named as not installed when it is missing, otherwise the I/O error.
fn launch_error(err: std::io::Error, program: &Path, purpose: &str) -> Error {
    if err.kind() == ErrorKind::NotFound {
        return Error::Config(format!("{purpose}, but `{}` is not installed", program.display()));
    }
    Error::Io(err)
}

#[cfg(test)]
mod tests;
