//! Reads the context window that pi reports for a model, which a written `context_limit` must not exceed.

use std::io::{self, Write as _};
use std::process::{Command, Stdio};

use egregore_config::context_limit::require_pi_window;
use egregore_contracts::ContextLimit;
use egregore_contracts::error::{Error, Result};
use serde_json::Value;

/// The suffixes that pi reads as a thinking level after a model's name.
const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Refuses a written limit above the window of `model`, as `pi_bin` lists it over RPC. pi does not run for the default
/// limit or a blank model.
///
/// A model that pi does not list passes, since pi reports an unknown model itself.
///
/// # Errors
///
/// Returns [`Error::Config`] if the limit is outside what the model accepts, or `pi_bin` cannot list its models.
pub fn require_model_window(pi_bin: &str, limit: &ContextLimit, model: &str) -> Result<()> {
    if *limit == ContextLimit::Default || model.trim().is_empty() {
        return Ok(());
    }
    match listed_window(&available_models(pi_bin)?, model.trim()) {
        Some(window) => require_pi_window(limit, model, window),
        None => Ok(()),
    }
}

/// Returns the models that pi's RPC mode lists. `pi --list-models` rounds their windows, such as 262,144 to `262.1K`.
fn available_models(pi_bin: &str) -> Result<Vec<Value>> {
    let cannot_run = |err: io::Error| Error::Config(format!("cannot run `{pi_bin}` to list its models: {err}"));
    let mut child = Command::new(pi_bin)
        .args(["--mode", "rpc", "--no-session", "--offline"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(cannot_run)?;
    if let Some(mut stdin) = child.stdin.take() {
        match stdin.write_all(b"{\"id\":\"models\",\"type\":\"get_available_models\"}\n") {
            // pi exited before it read the request, and its output says why.
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => {}
            written => written.map_err(cannot_run)?,
        }
    }
    let output = child.wait_with_output().map_err(cannot_run)?;
    models_response(&String::from_utf8_lossy(&output.stdout)).ok_or_else(|| {
        Error::Config(format!(
            "`{pi_bin} --mode rpc` listed no models and exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    })
}

fn models_response(frames: &str) -> Option<Vec<Value>> {
    frames
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|frame| frame["command"] == "get_available_models")?
        .pointer("/data/models")?
        .as_array()
        .cloned()
}

/// Returns the window of the model that `model` names, as `provider/id` or a bare id.
fn listed_window(models: &[Value], model: &str) -> Option<u64> {
    let named = |wanted: &str| {
        models.iter().find(|listed| {
            let id = listed["id"].as_str();
            let qualified = listed["provider"].as_str().zip(id).map(|(provider, id)| format!("{provider}/{id}"));
            id == Some(wanted) || qualified.as_deref() == Some(wanted)
        })
    };
    named(model).or_else(|| named(without_thinking_level(model)?))?["contextWindow"].as_u64()
}

fn without_thinking_level(model: &str) -> Option<&str> {
    let (name, level) = model.rsplit_once(':')?;
    THINKING_LEVELS.contains(&level).then_some(name)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use egregore_contracts::ContextLimit;
    use egregore_test_support::write_executable;

    use super::require_model_window;

    /// A `pi` that answers every request with one model, of 272,000 tokens.
    const LISTING_PI: &str = "#!/bin/sh\n\
        read -r request\n\
        printf '%s\\n' '{\"type\":\"extension_ui_request\",\"method\":\"setStatus\"}'\n\
        printf '%s\\n' '{\"id\":\"models\",\"type\":\"response\",\"command\":\"get_available_models\",\"success\":true,\
        \"data\":{\"models\":[{\"provider\":\"openai-codex\",\"id\":\"gpt-6-sol\",\"contextWindow\":272000}]}}'\n";

    fn fake_pi(label: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-pi-catalog-{label}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        let pi = dir.join("pi");
        write_executable(&pi, body).expect("write fake pi");
        pi
    }

    fn written(tokens: u64) -> ContextLimit {
        ContextLimit::Set { tokens, key: "harnesses.pi.context_limit".to_owned() }
    }

    #[test]
    fn a_written_limit_above_the_listed_window_is_refused() {
        // Setup
        let pi = fake_pi("above", LISTING_PI);
        let pi = pi.to_str().expect("path");

        // Execute
        let refusals = ["openai-codex/gpt-6-sol", "gpt-6-sol", "openai-codex/gpt-6-sol:high"]
            .map(|model| require_model_window(pi, &written(272_001), model).expect_err(model).to_string());
        let at_window = require_model_window(pi, &written(272_000), "openai-codex/gpt-6-sol");

        // Assert
        for refusal in refusals {
            assert!(refusal.contains("harnesses.pi.context_limit is 272001"), "{refusal}");
            assert!(refusal.contains("50000 to 272000"), "{refusal}");
        }
        assert!(at_window.is_ok(), "{at_window:?}");
    }

    #[test]
    fn a_model_that_pi_does_not_list_passes() {
        // Setup
        let pi = fake_pi("unlisted", LISTING_PI);

        // Execute
        let unlisted = require_model_window(pi.to_str().expect("path"), &written(900_000), "openrouter/qwen:free");

        // Assert
        assert!(unlisted.is_ok(), "{unlisted:?}");
    }

    #[test]
    fn the_default_limit_does_not_run_pi() {
        // Execute
        let unchecked = require_model_window("/no/such/pi", &ContextLimit::Default, "openai-codex/gpt-6-sol");

        // Assert
        assert!(unchecked.is_ok(), "{unchecked:?}");
    }

    #[test]
    fn a_pi_that_fails_to_list_models_refuses_a_written_limit_with_its_error() {
        // Setup
        let pi = fake_pi("failing", "#!/bin/sh\necho 'no credentials found' >&2\nexit 1\n");

        // Execute
        let refusal = require_model_window(pi.to_str().expect("path"), &written(200_000), "gpt-6-sol")
            .expect_err("refused")
            .to_string();

        // Assert
        assert!(refusal.contains("no credentials found"), "{refusal}");
    }
}
