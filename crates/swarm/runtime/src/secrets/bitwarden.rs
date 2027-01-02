//! Reads Bitwarden item passwords with the `bw` CLI, unlocking the vault at most once.

use std::path::Path;
use std::process::{Command, Stdio};

use egregore_config::secrets::Secret;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::keys::Password;

use super::{ReadEntries, UnlockFailure, launch_error, output_within, printed, run_for_output};

/// What `bw` is needed for, as errors say it.
const NEEDED_FOR: &str = "the secrets file names Bitwarden items";

/// What `bw unlock` says when it does not accept what it was handed, in the versions known so far.
const REFUSALS: [&str; 2] = ["decryption operation failed", "invalid master password"];

/// Returns the password of each `(secret, item)`, or why `bw` did not give it.
///
/// A `session` handed in is used as it is. Otherwise `bw unlock` asks for the master password on this terminal, and the
/// session it opens is locked again once every item is read.
pub(super) fn read_all(bw: &Path, session: Option<&str>, items: &[(Secret, &str)]) -> Result<ReadEntries> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(session) = session {
        return Ok(read_items(bw, session, items));
    }
    read_and_lock(bw, &unlock(bw)?, items)
}

/// Returns the entry of each `(secret, item)` from a vault that opens with what the operator `typed`, and locks the
/// vault again. `bw` reads the text on its standard input.
pub(super) fn read_all_with(
    bw: &Path,
    typed: &Password,
    items: &[(Secret, &str)],
) -> std::result::Result<ReadEntries, UnlockFailure> {
    let session = unlock_with(bw, typed)?;
    Ok(read_and_lock(bw, &session, items)?)
}

/// Reads the `items` and locks the vault again. When `bw` gave no value for some of them, a failed lock is told in the
/// reason of each of these, so that the values it did give are kept.
///
/// # Errors
///
/// Returns why the lock failed when `bw` gave every value.
fn read_and_lock(bw: &Path, session: &str, items: &[(Secret, &str)]) -> Result<ReadEntries> {
    let read = read_items(bw, session, items);
    let Err(unlocked) = lock(bw, session) else { return Ok(read) };
    if read.iter().all(|(_, value)| value.is_ok()) {
        return Err(unlocked);
    }
    let unlocked = unlocked.into_reason();
    let told = |err: Error| Error::Config(format!("{}. The vault stays unlocked: {unlocked}", err.into_reason()));
    Ok(read.into_iter().map(|(secret, value)| (secret, value.map_err(told))).collect())
}

/// Reads each `(secret, item)` until `bw` itself fails, and gives the items from there on that reason. A `bw` that hangs
/// is therefore waited for only once.
fn read_items(bw: &Path, session: &str, items: &[(Secret, &str)]) -> ReadEntries {
    let mut entries = ReadEntries::new();
    for (at, &(secret, item)) in items.iter().enumerate() {
        match read_item(bw, session, secret, item) {
            Ok(read) => entries.push((secret, read)),
            Err(err) => {
                let reason = err.into_reason();
                let unread = items.iter().skip(at);
                entries.extend(unread.map(|&(secret, _)| (secret, Err(Error::Config(reason.clone())))));
                break;
            }
        }
    }
    entries
}

/// Returns the password of `item`, or why `bw` did not give it.
///
/// # Errors
///
/// Returns an error when `bw` does not start or does not answer.
fn read_item(bw: &Path, session: &str, secret: Secret, item: &str) -> Result<Result<String>> {
    let mut command = Command::new(bw);
    command.args(["get", "password", item]).env("BW_SESSION", session);
    let output = output_within(&mut command, bw, NEEDED_FOR, "")?;
    Ok(printed(&output, bw, NEEDED_FOR).and_then(|text| match text.trim() {
        "" => Err(Error::Config(format!("Bitwarden item `{item}` has no password for {secret}"))),
        value => Ok(value.to_owned()),
    }))
}

/// Opens a session. `bw` prompts on this terminal's stdin and stderr and prints only the session key.
fn unlock(bw: &Path) -> Result<String> {
    let output = Command::new(bw)
        .args(["unlock", "--raw"])
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|err| launch_error(err, bw, NEEDED_FOR))?;
    let session = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || session.is_empty() {
        return Err(Error::Config("Bitwarden did not unlock (`bw unlock` failed)".to_owned()));
    }
    Ok(session)
}

/// Opens a session with what the operator `typed`. Quotes no output of `bw` in an error, since `bw` was handed the text.
fn unlock_with(bw: &Path, typed: &Password) -> std::result::Result<String, UnlockFailure> {
    let failed = |reason: &str| UnlockFailure::Failed(reason.to_owned());
    let mut command = Command::new(bw);
    command.args(["unlock", "--raw"]);
    let output = output_within(&mut command, bw, NEEDED_FOR, &format!("{}\n", typed.expose()))?;
    let session = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if output.status.success() && !session.is_empty() {
        return Ok(session);
    }
    let said = String::from_utf8_lossy(&output.stderr).to_lowercase();
    if REFUSALS.iter().any(|refusal| said.contains(refusal)) {
        return Err(UnlockFailure::Refused);
    }
    if said.contains("not logged in") {
        return Err(failed("Bitwarden is not logged in; run `bw login` in a terminal"));
    }
    Err(failed("Bitwarden did not unlock; run `bw unlock` in a terminal to see why"))
}

fn lock(bw: &Path, session: &str) -> Result<()> {
    let mut command = Command::new(bw);
    command.arg("lock").env("BW_SESSION", session);
    run_for_output(&mut command, bw, NEEDED_FOR).map(drop)
}
