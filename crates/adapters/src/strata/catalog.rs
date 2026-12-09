//! Checks that pi's model catalog lists a Strata model, refreshing the catalog once when it does not.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use egregore_domain::error::{Error, Result};
use egregore_domain::strata::StrataModel;

use super::process::{Exit, run_logged};

/// Time `pi update --models` gets to refresh the catalog.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(120);

/// Makes sure `pi_bin --list-models` lists `entry`, running `pi_bin update --models` once if it does not.
pub(super) fn ensure_listed(pi_bin: &str, entry: &StrataModel, refresh_log: &Path, poll: Duration) -> Result<()> {
    if is_listed(pi_bin, entry)? {
        return Ok(());
    }
    let refresh = [pi_bin.to_owned(), "update".to_owned(), "--models".to_owned()];
    if let Exit::Failed(reason) = run_logged(&refresh, refresh_log, Instant::now() + REFRESH_TIMEOUT, poll)? {
        return Err(Error::Config(format!("strata {}: pi update --models failed: {reason}", entry.model)));
    }
    if is_listed(pi_bin, entry)? {
        return Ok(());
    }
    Err(Error::Config(format!("strata {}: pi does not list the model even after pi update --models", entry.model)))
}

fn is_listed(pi_bin: &str, entry: &StrataModel) -> Result<bool> {
    let output = Command::new(pi_bin)
        .args(["--list-models", entry.served_id()])
        .stdin(Stdio::null())
        .output()
        .map_err(|err| Error::Config(format!("strata {}: cannot run `{pi_bin}`: {err}", entry.model)))?;
    if !output.status.success() {
        return Err(Error::Config(format!(
            "strata {}: {pi_bin} --list-models exited with {}: {}",
            entry.model,
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(lists_model(&String::from_utf8_lossy(&output.stdout), entry.provider(), entry.served_id()))
}

/// Returns whether a `pi --list-models` table has a row for `provider` and `id` in its first two columns.
fn lists_model(listing: &str, provider: &str, id: &str) -> bool {
    listing.lines().any(|line| {
        let mut columns = line.split_whitespace();
        columns.next() == Some(provider) && columns.next() == Some(id)
    })
}

#[cfg(test)]
mod tests {
    use super::lists_model;

    const LISTING: &str = "provider   model                   context  max-out  thinking  images\n\
                           llama.cpp  qwen4-35b-a3b-balanced  131.1K   131.1K   yes       no\n";

    #[test]
    fn a_row_must_match_both_provider_and_id() {
        assert!(lists_model(LISTING, "llama.cpp", "qwen4-35b-a3b-balanced"));
        assert!(!lists_model(LISTING, "llama.cpp", "qwen4-35b-a3b"));
        assert!(!lists_model(LISTING, "openrouter", "qwen4-35b-a3b-balanced"));
        assert!(!lists_model("No models matching \"qwen\"", "llama.cpp", "qwen"));
    }
}
