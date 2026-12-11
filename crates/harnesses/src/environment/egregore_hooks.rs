//! Gives every agent environment egregore's hooks in the form each harness takes them: `start` when a session starts,
//! `guard` before each file edit, `secrets` before each tool call, and `stop` when the agent finishes.

use std::env;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use egregore_domain::error::{Error, Result};

use super::Word;
use crate::shell_quote;

/// Pi extension that runs each hook from pi's events and blocks a tool call the guard or the secret guard refuses.
pub(super) const PI_EXTENSION: &str = include_str!("pi_egregore_hooks.ts");

/// Where the pi extension sits in the environment.
pub(super) const PI_EXTENSION_ENTRY: &str = "egregore-hooks.ts";

/// The hooks' name among agy's named hooks.
const ANTIGRAVITY_HOOK_NAME: &str = "egregore";

/// Claude Code tools that write a file.
const CLAUDE_EDIT_TOOLS: &str = "Edit|Write|MultiEdit";

/// agy tools that write a file.
const ANTIGRAVITY_EDIT_TOOLS: &str =
    "write_to_file|replace_file_content|multi_replace_file_content|create_file|edit_file";

/// Seconds a harness waits for `start`, `guard`, or `secrets`. Claude Code and agy run the call when a hook times
/// out, so this stays far above a secret scan's twentieth of a second.
const TIMEOUT_SECS: u64 = 30;

/// Seconds a harness waits for `stop`, which runs the project's `verify_cmd`, such as a whole test suite.
const STOP_TIMEOUT_SECS: u64 = 1800;

/// One of egregore's hooks: the `egregore hook` event it runs, the harness event that runs it, and the tools it
/// watches when it runs before a tool call.
struct Hook {
    event: &'static str,
    on: &'static str,
    tools: Option<&'static str>,
    timeout: u64,
}

impl Hook {
    const fn new(event: &'static str, on: &'static str, tools: Option<&'static str>, timeout: u64) -> Self {
        Self { event, on, tools, timeout }
    }
}

/// Egregore's hooks as run by one `egregore` binary, named by absolute path so an agent's `PATH` cannot change it.
#[derive(Debug, Clone)]
pub(super) struct EgregoreHooks {
    bin: PathBuf,
}

impl EgregoreHooks {
    /// Returns the hooks run by the binary launching the agent.
    pub(super) fn installed() -> Result<Self> {
        Ok(Self { bin: running_binary()? })
    }

    #[cfg(test)]
    pub(super) fn at(bin: &str) -> Self {
        Self { bin: PathBuf::from(bin) }
    }

    /// Adds the hooks to Claude Code `settings`, after the user's and the repository's own. `disableAllHooks` is forced
    /// false, since either could set it true.
    pub(super) fn join_claude_settings(&self, settings: &mut Map<String, Value>) -> Result<()> {
        settings.insert("disableAllHooks".to_owned(), Value::Bool(false));
        let hooks = settings.entry("hooks").or_insert_with(|| json!({}));
        let Value::Object(hooks) = hooks else {
            return Err(Error::Config("Claude Code settings hold `hooks` that are not an object".to_owned()));
        };
        for hook in Self::claude() {
            let entries = hooks.entry(hook.on).or_insert_with(|| json!([]));
            let Value::Array(entries) = entries else {
                return Err(Error::Config(format!("Claude Code settings hold `hooks.{}` that is not a list", hook.on)));
            };
            entries.push(self.entry("claude", &hook));
        }
        Ok(())
    }

    /// Adds the hooks to agy's named `hooks`, replacing any copy of its own the user's hooks file holds.
    pub(super) fn join_antigravity_hooks(&self, hooks: &mut Map<String, Value>) {
        let mut named = Map::from_iter([("enabled".to_owned(), Value::Bool(true))]);
        for hook in Self::antigravity() {
            let entries = named.entry(hook.on).or_insert_with(|| json!([]));
            if let Value::Array(entries) = entries {
                entries.push(self.entry("antigravity", &hook));
            }
        }
        hooks.insert(ANTIGRAVITY_HOOK_NAME.to_owned(), Value::Object(named));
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

    // The guard comes before the secret guard, so an edit to a guarded path is refused for that reason first.
    const fn claude() -> [Hook; 4] {
        [
            Hook::new("start", "SessionStart", None, TIMEOUT_SECS),
            Hook::new("guard", "PreToolUse", Some(CLAUDE_EDIT_TOOLS), TIMEOUT_SECS),
            Hook::new("secrets", "PreToolUse", Some("*"), TIMEOUT_SECS),
            Hook::new("stop", "Stop", None, STOP_TIMEOUT_SECS),
        ]
    }

    const fn antigravity() -> [Hook; 4] {
        [
            Hook::new("start", "SessionStart", None, TIMEOUT_SECS),
            Hook::new("guard", "PreToolUse", Some(ANTIGRAVITY_EDIT_TOOLS), TIMEOUT_SECS),
            Hook::new("secrets", "PreToolUse", Some("*"), TIMEOUT_SECS),
            Hook::new("stop", "Stop", None, STOP_TIMEOUT_SECS),
        ]
    }

    fn entry(&self, harness: &str, hook: &Hook) -> Value {
        let command = format!("{} hook {harness} {}", shell_quote(&self.bin.display().to_string()), hook.event);
        let mut entry = json!({ "hooks": [{ "type": "command", "command": command, "timeout": hook.timeout }] });
        if let (Some(tools), Value::Object(object)) = (hook.tools, &mut entry) {
            object.insert("matcher".to_owned(), Value::String(tools.to_owned()));
        }
        entry
    }
}

/// Returns the running binary's path. On Linux a binary replaced while it runs, as by `egregore update`, reads as
/// `<path> (deleted)`, and the replacement the hooks should run sits at `<path>`.
fn running_binary() -> Result<PathBuf> {
    let exe = env::current_exe()?;
    let replaced = exe.to_str().and_then(|path| path.strip_suffix(" (deleted)")).map(PathBuf::from);
    Ok(replaced.unwrap_or(exe))
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::{ANTIGRAVITY_HOOK_NAME, EgregoreHooks};

    fn object(value: &Value) -> Map<String, Value> {
        value.as_object().cloned().expect("an object")
    }

    fn command(entry: &Value) -> &str {
        entry["hooks"][0]["command"].as_str().expect("a command")
    }

    #[test]
    fn claude_settings_keep_their_own_hooks_and_gain_egregores_with_hooks_forced_on() {
        // Setup
        let mut settings = object(&json!({
            "disableAllHooks": true,
            "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"command": "./lint.sh"}]}], "Stop": []}
        }));

        // Execute
        EgregoreHooks::at("/opt/egregore bin/egregore").join_claude_settings(&mut settings).expect("join");

        // Assert
        assert_eq!(settings["disableAllHooks"], false);
        let pre_tool_use = &settings["hooks"]["PreToolUse"];
        assert_eq!(pre_tool_use[0]["hooks"][0]["command"], "./lint.sh");
        assert_eq!(pre_tool_use[1]["matcher"], "Edit|Write|MultiEdit");
        assert_eq!(command(&pre_tool_use[1]), "'/opt/egregore bin/egregore' hook claude guard");
        assert_eq!(pre_tool_use[2]["matcher"], "*");
        assert_eq!(command(&pre_tool_use[2]), "'/opt/egregore bin/egregore' hook claude secrets");
        assert_eq!(pre_tool_use[2]["hooks"][0]["timeout"], 30);
        assert_eq!(command(&settings["hooks"]["SessionStart"][0]), "'/opt/egregore bin/egregore' hook claude start");
        let stop = &settings["hooks"]["Stop"][0];
        assert_eq!(
            (command(stop), &stop["hooks"][0]["timeout"]),
            ("'/opt/egregore bin/egregore' hook claude stop", &json!(1800))
        );
    }

    #[test]
    fn claude_settings_with_unreadable_hooks_fail_the_launch() {
        // Setup
        let mut settings = object(&json!({"hooks": {"PreToolUse": "everything"}}));

        // Execute
        let joined = EgregoreHooks::at("/bin/egregore").join_claude_settings(&mut settings);

        // Assert
        assert!(joined.is_err());
    }

    #[test]
    fn the_antigravity_hooks_replace_a_disabled_copy_and_keep_every_other_hook() {
        // Setup
        let lint = json!({"PostToolUse": [{"matcher": "run_command", "hooks": [{"command": "./lint.sh"}]}]});
        let mut hooks = object(&json!({"lint": lint, ANTIGRAVITY_HOOK_NAME: {"enabled": false}}));

        // Execute
        EgregoreHooks::at("/bin/egregore").join_antigravity_hooks(&mut hooks);

        // Assert
        let ours = &hooks[ANTIGRAVITY_HOOK_NAME];
        assert_eq!(hooks["lint"], lint);
        assert_eq!(ours["enabled"], true);
        assert_eq!(command(&ours["SessionStart"][0]), "'/bin/egregore' hook antigravity start");
        assert_eq!(ours["PreToolUse"][0]["matcher"], super::ANTIGRAVITY_EDIT_TOOLS);
        assert_eq!(command(&ours["PreToolUse"][0]), "'/bin/egregore' hook antigravity guard");
        assert_eq!(command(&ours["PreToolUse"][1]), "'/bin/egregore' hook antigravity secrets");
        assert_eq!(command(&ours["Stop"][0]), "'/bin/egregore' hook antigravity stop");
    }
}
