//! Reads Bitwarden item passwords with the `bw` CLI, unlocking the vault at most once.

use std::env;
use std::path::Path;
use std::process::{Command, Stdio};

use egregore_domain::error::{Error, Result};
use egregore_domain::secrets::Secret;

use super::{launch_error, run_for_output};

/// What `bw` is needed for, as errors say it.
const NEEDED_FOR: &str = "the secrets file names Bitwarden items";

/// Returns the password of each `(secret, item)`.
///
/// A `BW_SESSION` in the environment is used as it is. Otherwise `bw unlock` asks for the master password on this
/// terminal, and the session it opens is locked again once every item is read.
pub(super) fn read_all(bw: &Path, items: &[(Secret, &str)]) -> Result<Vec<(Secret, String)>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(session) = env::var("BW_SESSION").ok().filter(|session| !session.trim().is_empty()) {
        return read_items(bw, &session, items);
    }
    let session = unlock(bw)?;
    let values = read_items(bw, &session, items);
    let locked = lock(bw, &session);
    let values = values?;
    locked?;
    Ok(values)
}

fn read_items(bw: &Path, session: &str, items: &[(Secret, &str)]) -> Result<Vec<(Secret, String)>> {
    items
        .iter()
        .map(|(secret, item)| {
            let mut command = Command::new(bw);
            command.args(["get", "password", item]).env("BW_SESSION", session).stdin(Stdio::null());
            let value = run_for_output(&mut command, bw, NEEDED_FOR)?;
            let value = value.trim().to_owned();
            if value.is_empty() {
                return Err(Error::Config(format!("Bitwarden item `{item}` has no password for {secret}")));
            }
            Ok((*secret, value))
        })
        .collect()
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

fn lock(bw: &Path, session: &str) -> Result<()> {
    let mut command = Command::new(bw);
    command.arg("lock").env("BW_SESSION", session).stdin(Stdio::null());
    run_for_output(&mut command, bw, NEEDED_FOR).map(drop)
}
