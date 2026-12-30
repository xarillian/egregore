//! Checks which hooks `agy` loads from an environment, from the reply of its `/hooks` command. `agy` answers that command
//! without a call to a model.

use std::fs;
use std::path::{Path, PathBuf};

use egregore_contracts::error::{Error, Result};
use egregore_harness_core::HarnessKind;
use egregore_harness_core::environment::EnvironmentSpec;
use egregore_harness_env::environment::{self, ANTIGRAVITY_HOOK_NAME, LaunchEnvironment, Machine};
use serde_json::Value;

use crate::flag_value;
use crate::launch::start;

/// Egregore's hooks in one environment, and the command that makes `agy` list what it loads there.
#[derive(Debug, Clone)]
pub struct AntigravityHooks {
    listing_command: Vec<String>,
    hooks_file: PathBuf,
    /// The command of each of egregore's hooks in `hooks_file`.
    commands: Vec<String>,
}

/// What `agy` says about egregore's hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookListing {
    Loaded,
    /// `agy` runs without all of the hooks, and why.
    NotLoaded(String),
    /// `agy` lists no hooks because of this error, as when nobody is signed in.
    Refused(String),
}

impl AntigravityHooks {
    /// Writes the environment that `spec` asks for, as a launch does, and reads egregore's hooks from it.
    ///
    /// # Errors
    ///
    /// Returns an error when the environment cannot be written, or when it holds none of egregore's hooks.
    pub fn prepare(spec: &EnvironmentSpec, machine: &Machine) -> Result<Self> {
        Self::of_launch(&environment::prepare(spec, HarnessKind::Antigravity, machine, None)?)
    }

    fn of_launch(launch: &LaunchEnvironment) -> Result<Self> {
        let dir = flag_value(&launch.flags, "--gemini_dir")
            .ok_or_else(|| Error::Config("the launch of agy names no environment directory".to_owned()))?;
        let hooks_file = Path::new(dir).join("config/hooks.json");
        let written: Value = serde_json::from_str(&fs::read_to_string(&hooks_file)?)
            .map_err(|err| Error::Config(format!("{} is not JSON: {err}", hooks_file.display())))?;
        let commands = written.get(ANTIGRAVITY_HOOK_NAME).map(hook_commands).unwrap_or_default();
        if commands.is_empty() {
            return Err(Error::Config(format!("{} holds none of egregore's hooks", hooks_file.display())));
        }
        let mut listing_command = start(launch, "agy");
        // `--output-format` must precede `--print` because `--print` takes an optional prompt.
        listing_command.extend(["--output-format", "json", "--print", "/hooks"].map(str::to_owned));
        Ok(Self { listing_command, hooks_file, commands })
    }

    /// Returns the argv that starts `agy` as a launch does and prints the hooks it loaded as JSON.
    #[must_use]
    pub fn listing_command(&self) -> &[String] {
        &self.listing_command
    }

    /// Returns whether `reply`, what the listing command prints, holds each of the hooks. An `egregore` hook from another
    /// file does not count, since the operator can have a hook of that name.
    #[must_use]
    pub fn read_listing(&self, reply: &Value) -> HookListing {
        if reply.get("status").and_then(Value::as_str) == Some("ERROR") {
            let error = reply.get("error").and_then(Value::as_str).unwrap_or("agy gave no reason");
            return HookListing::Refused(error.to_owned());
        }
        let listed = reply.pointer("/command/data/hooks").and_then(Value::as_array);
        let Some(ours) = listed.into_iter().flatten().find(|hook| self.is_enabled_here(hook)) else {
            return HookListing::NotLoaded(format!("it lists no enabled hook from {}", self.hooks_file.display()));
        };
        let actions: Vec<&str> = ours
            .get("actions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|action| action.get("command")?.as_str())
            .collect();
        let missing: Vec<&str> =
            self.commands.iter().map(String::as_str).filter(|command| !actions.contains(command)).collect();
        if missing.is_empty() {
            HookListing::Loaded
        } else {
            HookListing::NotLoaded(format!("it does not list {}", missing.join(", ")))
        }
    }

    fn is_enabled_here(&self, hook: &Value) -> bool {
        hook.get("name").and_then(Value::as_str) == Some(ANTIGRAVITY_HOOK_NAME)
            && hook.get("enabled") == Some(&Value::Bool(true))
            && hook.get("source").and_then(Value::as_str).is_some_and(|source| self.is_hooks_file(Path::new(source)))
    }

    /// Returns whether `source` is the environment's hooks file, by whichever path `agy` resolved it to.
    fn is_hooks_file(&self, source: &Path) -> bool {
        source == self.hooks_file
            || matches!((source.canonicalize(), self.hooks_file.canonicalize()), (Ok(a), Ok(b)) if a == b)
    }
}

/// Returns the command of each handler of `named`, one of agy's named hooks. The handlers of a tool event sit in groups,
/// and those of another event do not.
fn hook_commands(named: &Value) -> Vec<String> {
    let entries =
        named.as_object().into_iter().flat_map(|events| events.values()).filter_map(Value::as_array).flatten();
    entries
        .flat_map(|entry| {
            entry.get("hooks").and_then(Value::as_array).map_or_else(|| vec![entry], |all| all.iter().collect())
        })
        .filter_map(|handler| handler.get("command")?.as_str())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use egregore_harness_env::environment::LaunchEnvironment;
    use serde_json::{Value, json};

    use super::{AntigravityHooks, HookListing};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// An environment whose `egregore` hook guards tool calls with `eg secrets` and ends a session with `eg stop`.
    struct Environment(PathBuf);

    impl Environment {
        fn new() -> Self {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("egregore-loaded-hooks-{}-{id}", std::process::id()));
            drop(fs::remove_dir_all(&dir));
            fs::create_dir_all(dir.join("config")).expect("environment");
            let hooks = json!({
                "memory": {"Stop": [{"command": "memory ingest"}]},
                "egregore": {
                    "enabled": true,
                    "PreToolUse": [{"matcher": "*", "hooks": [{"command": "eg secrets"}]}],
                    "Stop": [{"command": "eg stop"}],
                },
            });
            fs::write(dir.join("config/hooks.json"), hooks.to_string()).expect("hooks");
            Self(dir)
        }

        fn hooks(&self) -> AntigravityHooks {
            let flags = vec!["--gemini_dir".to_owned(), self.0.display().to_string()];
            AntigravityHooks::of_launch(&LaunchEnvironment { prefix: vec!["env".to_owned()], flags }).expect("hooks")
        }

        fn source(&self) -> String {
            self.0.join("config/hooks.json").display().to_string()
        }
    }

    impl Drop for Environment {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    fn listing(source: &str, enabled: &Value, commands: &[&str]) -> Value {
        let actions: Vec<Value> = commands.iter().map(|command| json!({"command": command})).collect();
        let hook = json!({"name": "egregore", "enabled": enabled, "source": source, "actions": actions});
        json!({"status": "SUCCESS", "command": {"data": {"hooks": [hook]}}})
    }

    #[test]
    fn the_listing_starts_agy_as_a_launch_does_and_asks_for_json() {
        // Setup
        let environment = Environment::new();

        // Execute
        let hooks = environment.hooks();

        // Assert
        let dir = environment.0.display().to_string();
        let expected = ["env", "agy", "--gemini_dir", &dir, "--output-format", "json", "--print", "/hooks"];
        assert_eq!(hooks.listing_command(), expected);
    }

    #[test]
    fn hooks_count_as_loaded_only_when_enabled_complete_and_from_the_environments_own_file() {
        // Setup
        let environment = Environment::new();
        let source = environment.source();
        let all = ["eg secrets", "eg stop"];
        let replies = [
            listing(&source, &json!(true), &all),
            listing(&source, &json!(false), &all),
            listing("/home/me/.gemini/config/hooks.json", &json!(true), &all),
            listing(&source, &json!(true), &["eg secrets"]),
            json!({"status": "SUCCESS"}),
        ];

        // Execute
        let read = replies.map(|reply| environment.hooks().read_listing(&reply));

        // Assert
        assert_eq!(read[0], HookListing::Loaded);
        assert!(read[1..].iter().all(|listing| matches!(listing, HookListing::NotLoaded(_))), "{read:?}");
        assert_eq!(read[3], HookListing::NotLoaded("it does not list eg stop".to_owned()));
    }

    #[test]
    fn hooks_that_agy_lists_under_the_real_path_of_a_linked_environment_are_loaded() {
        // Setup
        let environment = Environment::new();
        let link = environment.0.with_extension("link");
        std::os::unix::fs::symlink(&environment.0, &link).expect("link");
        let listed = link.join("config/hooks.json").display().to_string();

        // Execute
        let read = environment.hooks().read_listing(&listing(&listed, &json!(true), &["eg secrets", "eg stop"]));

        // Assert
        fs::remove_file(&link).expect("remove link");
        assert_eq!(read, HookListing::Loaded);
    }

    #[test]
    fn an_error_reply_says_nothing_about_the_hooks() {
        // Setup
        let environment = Environment::new();
        let reply = json!({"status": "ERROR", "error": "authentication failed or timed out"});

        // Execute
        let read = environment.hooks().read_listing(&reply);

        // Assert
        assert_eq!(read, HookListing::Refused("authentication failed or timed out".to_owned()));
    }
}
