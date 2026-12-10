//! Gives every agent environment the secret guard, `egregore hook <harness> secrets` before each tool call, in the
//! form each harness takes it.

use std::env;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use egregore_domain::error::{Error, Result};

use super::Word;
use crate::shell_quote;

/// Pi extension that sends each tool call to the guard and blocks the call when the guard refuses or fails.
pub(super) const PI_EXTENSION: &str = include_str!("pi_secret_guard.ts");

/// Where the pi extension sits in the environment.
pub(super) const PI_EXTENSION_ENTRY: &str = "secret-guard.ts";

/// The guard's name among agy's named hooks.
const ANTIGRAVITY_HOOK_NAME: &str = "egregore-secret-guard";

/// Seconds a harness waits for the guard. Claude Code and agy run the call when a hook times out, so this stays far
/// above a scan's twentieth of a second.
const TIMEOUT_SECS: u64 = 30;

/// The guard as run by one `egregore` binary, named by absolute path so an agent's `PATH` cannot change it.
#[derive(Debug, Clone)]
pub(super) struct SecretGuard {
    bin: PathBuf,
}

impl SecretGuard {
    /// Returns the guard run by the binary launching the agent.
    pub(super) fn installed() -> Result<Self> {
        Ok(Self { bin: running_binary()? })
    }

    #[cfg(test)]
    pub(super) fn at(bin: &str) -> Self {
        Self { bin: PathBuf::from(bin) }
    }

    /// Adds the guard to Claude Code `settings`, after the user's and the repository's own hooks. `disableAllHooks` is
    /// forced false, since either could set it true.
    pub(super) fn join_claude_settings(&self, settings: &mut Map<String, Value>) -> Result<()> {
        settings.insert("disableAllHooks".to_owned(), Value::Bool(false));
        let hooks = settings.entry("hooks").or_insert_with(|| json!({}));
        let Value::Object(hooks) = hooks else {
            return Err(Error::Config("Claude Code settings hold `hooks` that are not an object".to_owned()));
        };
        let pre_tool_use = hooks.entry("PreToolUse").or_insert_with(|| json!([]));
        let Value::Array(entries) = pre_tool_use else {
            return Err(Error::Config("Claude Code settings hold `hooks.PreToolUse` that is not a list".to_owned()));
        };
        entries.push(self.on_every_tool("claude"));
        Ok(())
    }

    /// Adds the guard to agy's named `hooks`, replacing any copy of its own the user's hooks file holds.
    pub(super) fn join_antigravity_hooks(&self, hooks: &mut Map<String, Value>) {
        let hook = json!({ "enabled": true, "PreToolUse": [self.on_every_tool("antigravity")] });
        hooks.insert(ANTIGRAVITY_HOOK_NAME.to_owned(), hook);
    }

    /// Returns the pi flags that load the extension written at [`PI_EXTENSION_ENTRY`] and tell it which binary to run.
    pub(super) fn pi_flags(&self) -> [Word; 4] {
        [
            Word::plain("-e"),
            Word::entry(PI_EXTENSION_ENTRY),
            Word::plain("--egregore-bin"),
            Word::Plain(self.bin.display().to_string()),
        ]
    }

    fn on_every_tool(&self, harness: &str) -> Value {
        let command = format!("{} hook {harness} secrets", shell_quote(&self.bin.display().to_string()));
        json!({ "matcher": "*", "hooks": [{ "type": "command", "command": command, "timeout": TIMEOUT_SECS }] })
    }
}

/// Returns the running binary's path. On Linux a binary replaced while it runs, as by `egregore update`, reads as
/// `<path> (deleted)`, and the replacement the guard should run sits at `<path>`.
fn running_binary() -> Result<PathBuf> {
    let exe = env::current_exe()?;
    let replaced = exe.to_str().and_then(|path| path.strip_suffix(" (deleted)")).map(PathBuf::from);
    Ok(replaced.unwrap_or(exe))
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::{ANTIGRAVITY_HOOK_NAME, SecretGuard};

    fn object(value: &Value) -> Map<String, Value> {
        value.as_object().cloned().expect("an object")
    }

    #[test]
    fn claude_settings_keep_their_own_hooks_and_gain_the_guard_with_hooks_forced_on() {
        let mut settings = object(&json!({
            "disableAllHooks": true,
            "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"command": "./lint.sh"}]}], "Stop": []}
        }));

        SecretGuard::at("/opt/egregore bin/egregore").join_claude_settings(&mut settings).expect("join");

        assert_eq!(settings["disableAllHooks"], false);
        let entries = &settings["hooks"]["PreToolUse"];
        assert_eq!(entries[0]["hooks"][0]["command"], "./lint.sh");
        assert_eq!(entries[1]["matcher"], "*");
        assert_eq!(entries[1]["hooks"][0]["command"], "'/opt/egregore bin/egregore' hook claude secrets");
        assert_eq!(entries[1]["hooks"][0]["timeout"], 30);
        assert_eq!(settings["hooks"]["Stop"], json!([]));
    }

    #[test]
    fn claude_settings_with_unreadable_hooks_fail_the_launch() {
        let mut settings = object(&json!({"hooks": {"PreToolUse": "everything"}}));

        assert!(SecretGuard::at("/bin/egregore").join_claude_settings(&mut settings).is_err());
    }

    #[test]
    fn the_antigravity_hook_replaces_a_disabled_copy_and_keeps_every_other_hook() {
        let lint = json!({"PostToolUse": [{"matcher": "run_command", "hooks": [{"command": "./lint.sh"}]}]});
        let mut hooks = object(&json!({"lint": lint, ANTIGRAVITY_HOOK_NAME: {"enabled": false}}));

        SecretGuard::at("/bin/egregore").join_antigravity_hooks(&mut hooks);

        assert_eq!(hooks["lint"], lint);
        assert_eq!(hooks[ANTIGRAVITY_HOOK_NAME]["enabled"], true);
        assert_eq!(
            hooks[ANTIGRAVITY_HOOK_NAME]["PreToolUse"][0]["hooks"][0]["command"],
            "'/bin/egregore' hook antigravity secrets"
        );
    }
}
