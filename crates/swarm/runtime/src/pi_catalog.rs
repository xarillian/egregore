//! Reads the context window that pi reports for a model, which a written `context_limit` must not exceed.

use std::io::{self, BufRead as _, BufReader, Read, Write as _};
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use egregore_config::context_limit::require_pi_window;
use egregore_contracts::ContextLimit;
use egregore_contracts::error::{Error, Result};
use serde_json::Value;

/// Longest that pi may take to list its models, since the launch waits for the list.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// The suffixes that pi reads as a thinking level after a model's name.
const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Refuses a written limit above the window of `model`, as `pi_bin` lists it over RPC. pi does not run for the default
/// limit or a blank model.
///
/// A model that pi does not list passes, since pi reports an unknown model itself.
///
/// # Errors
///
/// Returns [`Error::Config`] if the limit is outside what the model accepts, or `pi_bin` cannot list its models within
/// 30 seconds.
pub fn require_model_window(pi_bin: &str, limit: &ContextLimit, model: &str) -> Result<()> {
    require_model_window_within(pi_bin, limit, model, LIST_TIMEOUT)
}

fn require_model_window_within(pi_bin: &str, limit: &ContextLimit, model: &str, timeout: Duration) -> Result<()> {
    if *limit == ContextLimit::Default || model.trim().is_empty() {
        return Ok(());
    }
    match listed_window(&available_models(pi_bin, timeout)?, model.trim()) {
        Some(window) => require_pi_window(limit, model, window),
        None => Ok(()),
    }
}

/// Returns the models that pi's RPC mode lists. `pi --list-models` rounds their windows, such as 262,144 to `262.1K`.
fn available_models(pi_bin: &str, timeout: Duration) -> Result<Vec<Value>> {
    let cannot_run = |err: io::Error| Error::Config(format!("cannot run `{pi_bin}` to list its models: {err}"));
    let mut child = Command::new(pi_bin)
        .args(["--mode", "rpc", "--no-session", "--offline"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(cannot_run)?;
    request_models(&mut child).map_err(cannot_run)?;
    let deadline = Instant::now() + timeout;
    let listed = read_in_background(child.stdout.take(), read_models);
    let errors = read_in_background(child.stderr.take(), read_errors);
    let answer = listed.recv_timeout(timeout);
    // Stop pi whether or not it answered, so that a stalled one does not outlive the launch.
    child.kill().map_err(cannot_run)?;
    let status = child.wait().map_err(cannot_run)?;
    let stalled = || Error::Config(format!("`{pi_bin} --mode rpc` did not list its models within {timeout:?}"));
    match answer {
        Ok(Ok(Some(models))) => Ok(models),
        Ok(Ok(None)) => {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(said) = errors.recv_timeout(left) else {
                return Err(stalled());
            };
            let said = said.map_err(cannot_run)?;
            Err(Error::Config(format!("`{pi_bin} --mode rpc` listed no models and exited with {status}: {said}")))
        }
        Ok(Err(err)) => Err(cannot_run(err)),
        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => Err(stalled()),
    }
}

/// Writes the request for pi's models, and closes pi's stdin.
fn request_models(child: &mut Child) -> io::Result<()> {
    let Some(mut stdin) = child.stdin.take() else {
        return Ok(());
    };
    match stdin.write_all(b"{\"id\":\"models\",\"type\":\"get_available_models\"}\n") {
        // pi exited before it read the request, and its output says why.
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        written => written,
    }
}

/// Reads `pipe` on its own thread, so that the caller can stop waiting for it.
fn read_in_background<P: Send + 'static, T: Send + 'static>(
    pipe: Option<P>,
    read: fn(P) -> io::Result<T>,
) -> Receiver<io::Result<T>> {
    let (send, answer) = mpsc::channel();
    if let Some(pipe) = pipe {
        drop(thread::spawn(move || drop(send.send(read(pipe)))));
    }
    answer
}

/// Returns the models of the first frame that answers the request, or `None` when pi closes `stdout` without one.
fn read_models(stdout: ChildStdout) -> io::Result<Option<Vec<Value>>> {
    for line in BufReader::new(stdout).lines() {
        if let Some(models) = models_in(&line?) {
            return Ok(Some(models));
        }
    }
    Ok(None)
}

fn read_errors(mut stderr: ChildStderr) -> io::Result<String> {
    let mut said = Vec::new();
    stderr.read_to_end(&mut said)?;
    Ok(String::from_utf8_lossy(&said).trim().to_owned())
}

fn models_in(line: &str) -> Option<Vec<Value>> {
    let frame = serde_json::from_str::<Value>(line).ok()?;
    if frame["command"] != "get_available_models" {
        return None;
    }
    frame.pointer("/data/models")?.as_array().cloned()
}

/// Returns the window of the model that `model` names, as `provider/id` or a bare id. Several providers can list a bare
/// id, and pi chooses among them, so the largest window counts.
fn listed_window(models: &[Value], model: &str) -> Option<u64> {
    let largest = |wanted: &str| {
        let named = models.iter().filter(|listed| {
            let id = listed["id"].as_str();
            let qualified = listed["provider"].as_str().zip(id).map(|(provider, id)| format!("{provider}/{id}"));
            id == Some(wanted) || qualified.as_deref() == Some(wanted)
        });
        named.filter_map(|listed| listed["contextWindow"].as_u64()).max()
    };
    largest(model).or_else(|| largest(without_thinking_level(model)?))
}

fn without_thinking_level(model: &str) -> Option<&str> {
    let (name, level) = model.rsplit_once(':')?;
    THINKING_LEVELS.contains(&level).then_some(name)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

    use egregore_contracts::ContextLimit;
    use egregore_test_support::write_executable;

    use super::{require_model_window, require_model_window_within};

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
    fn an_error_that_arrives_after_pi_closes_its_output_is_still_quoted() {
        // Setup: a background process holds stderr, as a wrapper's logger does.
        let pi = fake_pi("late", "#!/bin/sh\n(sleep 0.3; echo 'late failure' >&2) >/dev/null &\nexit 1\n");

        // Execute
        let refusal = require_model_window(pi.to_str().expect("path"), &written(200_000), "gpt-6-sol")
            .expect_err("refused")
            .to_string();

        // Assert
        assert!(refusal.contains("late failure"), "{refusal}");
    }

    #[test]
    fn a_bare_model_id_takes_the_largest_window_that_any_provider_lists_for_it() {
        // Setup
        let pi = fake_pi(
            "providers",
            "#!/bin/sh\nread -r request\nprintf '%s\\n' '{\"command\":\"get_available_models\",\"data\":{\"models\":[\
             {\"provider\":\"openai-codex\",\"id\":\"gpt-6-sol\",\"contextWindow\":272000},\
             {\"provider\":\"openrouter\",\"id\":\"gpt-6-sol\",\"contextWindow\":1000000}]}}'\n",
        );
        let pi = pi.to_str().expect("path");

        // Execute
        let bare = require_model_window(pi, &written(500_000), "gpt-6-sol");
        let qualified = require_model_window(pi, &written(500_000), "openai-codex/gpt-6-sol");

        // Assert
        assert!(bare.is_ok(), "{bare:?}");
        assert!(qualified.is_err(), "{qualified:?}");
    }

    #[test]
    fn a_pi_that_stalls_is_stopped_and_refuses_the_written_limit() {
        // Setup
        let pi = fake_pi("stalled", "#!/bin/sh\nexec sleep 30\n");
        let timeout = Duration::from_millis(200);

        // Execute
        let refusal = require_model_window_within(pi.to_str().expect("path"), &written(200_000), "gpt-6-sol", timeout)
            .expect_err("refused")
            .to_string();

        // Assert
        assert!(refusal.contains("did not list its models"), "{refusal}");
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
