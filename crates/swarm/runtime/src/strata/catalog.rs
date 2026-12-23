//! Checks that pi's model catalog lists a Strata model, registering it in pi's `models.json` when it does not.
//!
//! `pi update --models` cannot do this: it refreshes catalogs without loading extensions, and pi's `llama.cpp`
//! provider is a built-in extension, so its stored catalog only changes inside an interactive or RPC session, after
//! `--model` has already been resolved.

use std::path::Path;
use std::process::{Command, Stdio};

use egregore_config::strata::StrataModel;
use egregore_contracts::error::{Error, Result};

use super::pi_models;
use super::probe::served_model;

/// Makes sure `pi_bin --list-models` lists `entry`, adding it to `<pi_agent_dir>/models.json` once if it does not.
pub(super) fn ensure_listed(pi_bin: &str, pi_agent_dir: &Path, entry: &StrataModel) -> Result<()> {
    if is_listed(pi_bin, pi_agent_dir, entry)? {
        return Ok(());
    }
    let models_json = pi_agent_dir.join("models.json");
    pi_models::register(&models_json, entry, served_model(entry)?)?;
    if is_listed(pi_bin, pi_agent_dir, entry)? {
        return Ok(());
    }
    Err(Error::Config(format!(
        "strata {}: pi does not list the model even after egregore added it to {}",
        entry.model,
        models_json.display()
    )))
}

fn is_listed(pi_bin: &str, pi_agent_dir: &Path, entry: &StrataModel) -> Result<bool> {
    let output = Command::new(pi_bin)
        .args(["--list-models", entry.served_id()])
        .env("PI_CODING_AGENT_DIR", pi_agent_dir)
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
        // Execute / Assert
        assert!(lists_model(LISTING, "llama.cpp", "qwen4-35b-a3b-balanced"));
        assert!(!lists_model(LISTING, "llama.cpp", "qwen4-35b-a3b"));
        assert!(!lists_model(LISTING, "openrouter", "qwen4-35b-a3b-balanced"));
        assert!(!lists_model("No models matching \"qwen\"", "llama.cpp", "qwen"));
    }
}
