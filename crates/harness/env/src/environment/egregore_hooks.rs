//! Gives every agent environment egregore's hooks in the form each harness takes them: `start` when a session starts,
//! `guard` before each file edit, `secrets` before each tool call, `filter` after each shell command, and `stop` when
//! the agent finishes.

use std::env;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use egregore_contracts::error::{Error, Result};
use egregore_harness_core::environment::Compaction;
use egregore_harness_core::{HarnessKind, HookEvent};

use super::Word;
use crate::shell_quote;

/// Pi extension that runs each hook from pi's events, blocks a tool call the guard or the secret guard refuses, and
/// replaces a shell command's output with the filtered copy.
pub(super) const PI_EXTENSION: &str = include_str!("pi_egregore_hooks.ts");

/// Where the pi extension sits in the environment.
pub(super) const PI_EXTENSION_ENTRY: &str = "egregore-hooks.ts";

/// The hooks' name among agy's named hooks.
pub const ANTIGRAVITY_HOOK_NAME: &str = "egregore";

/// Claude Code tools that write a file.
const CLAUDE_EDIT_TOOLS: &str = "Edit|Write|MultiEdit";

/// agy tools that write a file.
const ANTIGRAVITY_EDIT_TOOLS: &str =
    "write_file|write_to_file|replace_file_content|multi_replace_file_content|create_file|edit_file";

/// Seconds a harness waits for `start`, `guard`, `secrets`, or `filter`. Claude Code and agy run the call when a hook times
/// out, so this stays far above a secret scan's twentieth of a second.
const TIMEOUT_SECS: u64 = 30;

/// Seconds a harness waits for `stop`, which runs the project's `verify_cmd`, such as a whole test suite.
const STOP_TIMEOUT_SECS: u64 = 1800;

/// Events wired into launched agent environments, in canonical order.
const LAUNCH_EVENTS: [HookEvent; 5] =
    [HookEvent::Start, HookEvent::Guard, HookEvent::Secrets, HookEvent::Filter, HookEvent::Stop];

/// One of egregore's hooks: the `egregore hook` event it runs, the harness event that runs it, and the tools it
/// watches when it runs before or after a tool call.
struct Hook {
    event: HookEvent,
    on: &'static str,
    tools: Option<&'static str>,
    timeout: u64,
}

impl Hook {
    const fn new(event: HookEvent, on: &'static str, tools: Option<&'static str>, timeout: u64) -> Self {
        Self { event, on, tools, timeout }
    }
}

/// One harness's table of egregore's hooks, one per launch event.
type Hooks = [Hook; LAUNCH_EVENTS.len()];

/// Egregore's hooks for one launched environment, as run by one `egregore` binary, named by absolute path so an
/// agent's `PATH` cannot change it.
#[derive(Debug, Clone)]
pub(super) struct EgregoreHooks {
    bin: PathBuf,
    events: Vec<HookEvent>,
}

impl EgregoreHooks {
    /// Returns the hooks for `events`, run by the binary launching the agent.
    pub(super) fn installed(events: &[HookEvent]) -> Result<Self> {
        Ok(Self { bin: running_binary()?, events: events.to_vec() })
    }

    #[cfg(test)]
    pub(super) fn at(bin: &str, events: &[HookEvent]) -> Self {
        Self { bin: PathBuf::from(bin), events: events.to_vec() }
    }

    /// Adds the hooks to Claude Code `settings`, after the user's and the repository's own, and the status line command
    /// that reports usage limits. `disableAllHooks` is forced false, since either could set it true.
    pub(super) fn join_claude_settings(&self, settings: &mut Map<String, Value>) -> Result<()> {
        settings.insert("disableAllHooks".to_owned(), Value::Bool(false));
        let hooks = settings.entry("hooks").or_insert_with(|| json!({}));
        let Value::Object(hooks) = hooks else {
            return Err(Error::Config("Claude Code settings hold `hooks` that are not an object".to_owned()));
        };
        for hook in self.enabled(HarnessKind::Claude, CLAUDE_EDIT_TOOLS) {
            let entries = hooks.entry(hook.on).or_insert_with(|| json!([]));
            let Value::Array(entries) = entries else {
                return Err(Error::Config(format!("Claude Code settings hold `hooks.{}` that is not a list", hook.on)));
            };
            entries.push(grouped(&self.handler("claude", &hook), hook.tools));
        }
        self.wrap_status_line(settings);
        Ok(())
    }

    /// Puts `egregore hook claude-status-line` in front of the status line command that `settings` hold, which it runs.
    /// The status line keeps its other settings, such as `padding`.
    fn wrap_status_line(&self, settings: &mut Map<String, Value>) {
        let mut status_line = match settings.remove("statusLine") {
            Some(Value::Object(status_line)) => status_line,
            _ => Map::new(),
        };
        let mut command = self.hook_command("claude-status-line");
        if let Some(own) = status_line.get("command").and_then(Value::as_str) {
            command = format!("{command} --then {}", shell_quote(own));
        }
        status_line.insert("type".to_owned(), Value::String("command".to_owned()));
        status_line.insert("command".to_owned(), Value::String(command));
        settings.insert("statusLine".to_owned(), Value::Object(status_line));
    }

    /// Adds the hooks to agy's named `hooks`, replacing any copy of its own the user's hooks file holds. agy groups only
    /// the handlers of tool events. When another event holds a group, a session refuses the whole file, although `/hooks`
    /// still lists its hooks.
    pub(super) fn join_antigravity_hooks(&self, hooks: &mut Map<String, Value>) {
        let mut named = Map::from_iter([("enabled".to_owned(), Value::Bool(true))]);
        for hook in self.enabled(HarnessKind::Antigravity, ANTIGRAVITY_EDIT_TOOLS) {
            let entries = named.entry(hook.on).or_insert_with(|| json!([]));
            if let Value::Array(entries) = entries {
                let handler = self.handler("antigravity", &hook);
                entries.push(if hook.tools.is_some() { grouped(&handler, hook.tools) } else { handler });
            }
        }
        hooks.insert(ANTIGRAVITY_HOOK_NAME.to_owned(), Value::Object(named));
    }

    /// Returns the pi flags that load the extension written at [`PI_EXTENSION_ENTRY`] and tell it which binary to run,
    /// which hooks, and where to compact. Without that last flag the extension leaves compaction to pi.
    pub(super) fn pi_flags(&self, compaction: Compaction) -> Vec<Word> {
        let events: Vec<_> =
            LAUNCH_EVENTS.into_iter().filter(|event| self.events.contains(event)).map(HookEvent::name).collect();
        let mut flags = vec![
            Word::plain("-e"),
            Word::entry(PI_EXTENSION_ENTRY),
            Word::plain("--egregore-bin"),
            Word::Plain(self.bin.display().to_string()),
            Word::plain("--egregore-hooks"),
            Word::Plain(events.join(",")),
        ];
        if let Compaction::At(tokens) = compaction {
            flags.extend([Word::plain("--egregore-compact-at"), Word::Plain(tokens.to_string())]);
        }
        flags
    }

    /// Returns the hooks of `events` for `harness`, whose file-writing tools `edit_tools` names. Claude Code and agy
    /// share event names and matcher syntax, so only the tools differ.
    fn enabled(&self, harness: HarnessKind, edit_tools: &'static str) -> impl Iterator<Item = Hook> + '_ {
        let hooks: Hooks = [
            Hook::new(HookEvent::Start, "SessionStart", None, TIMEOUT_SECS),
            Hook::new(HookEvent::Guard, "PreToolUse", Some(edit_tools), TIMEOUT_SECS),
            Hook::new(HookEvent::Secrets, "PreToolUse", Some("*"), TIMEOUT_SECS),
            Hook::new(HookEvent::Filter, "PostToolUse", Some(harness.shell_tool()), TIMEOUT_SECS),
            Hook::new(HookEvent::Stop, "Stop", None, STOP_TIMEOUT_SECS),
        ];
        hooks.into_iter().filter(|hook| self.events.contains(&hook.event))
    }

    fn hook_command(&self, args: &str) -> String {
        format!("{} hook {args}", shell_quote(&self.bin.display().to_string()))
    }

    fn handler(&self, harness: &str, hook: &Hook) -> Value {
        let command = self.hook_command(&format!("{harness} {}", hook.event.name()));
        json!({ "type": "command", "command": command, "timeout": hook.timeout })
    }
}

/// Returns `handler` in a group of its own, which watches `tools` when there are any.
fn grouped(handler: &Value, tools: Option<&str>) -> Value {
    let mut group = json!({ "hooks": [handler] });
    if let (Some(tools), Value::Object(group)) = (tools, &mut group) {
        group.insert("matcher".to_owned(), Value::String(tools.to_owned()));
    }
    group
}

/// Returns the running binary's path. On Linux a binary replaced while it runs, as by `egregore update`, reads as
/// `<path> (deleted)`, and the replacement the hooks should run sits at `<path>`.
pub(crate) fn running_binary() -> Result<PathBuf> {
    let exe = env::current_exe()?;
    let replaced = exe.to_str().and_then(|path| path.strip_suffix(" (deleted)")).map(PathBuf::from);
    Ok(replaced.unwrap_or(exe))
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use egregore_harness_core::HookEvent;
    use egregore_harness_core::environment::Compaction;

    use super::{ANTIGRAVITY_HOOK_NAME, EgregoreHooks};

    const ALL_EVENTS: &[HookEvent] =
        &[HookEvent::Start, HookEvent::Guard, HookEvent::Secrets, HookEvent::Filter, HookEvent::Stop];
    const SECRETS_AND_FILTER: &[HookEvent] = &[HookEvent::Secrets, HookEvent::Filter];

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
        EgregoreHooks::at("/opt/egregore bin/egregore", ALL_EVENTS).join_claude_settings(&mut settings).expect("join");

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
        let post_tool_use = &settings["hooks"]["PostToolUse"][0];
        assert_eq!(post_tool_use["matcher"], "Bash");
        assert_eq!(command(post_tool_use), "'/opt/egregore bin/egregore' hook claude filter");
        let stop = &settings["hooks"]["Stop"][0];
        assert_eq!(
            (command(stop), &stop["hooks"][0]["timeout"]),
            ("'/opt/egregore bin/egregore' hook claude stop", &json!(1800))
        );
    }

    #[test]
    fn the_status_line_reports_limits_and_then_runs_the_users_own_command_with_its_other_settings() {
        // Setup
        let own = json!({"type": "command", "command": "echo 'hi'", "padding": 2});
        let joined = |settings: Value| {
            let mut settings = object(&settings);
            EgregoreHooks::at("/opt/egregore bin/egregore", ALL_EVENTS)
                .join_claude_settings(&mut settings)
                .expect("join");
            settings["statusLine"].clone()
        };

        // Execute
        let [with, without] = [json!({"statusLine": own}), json!({})].map(joined);

        // Assert
        let command = "'/opt/egregore bin/egregore' hook claude-status-line";
        let then = format!("{command} --then {}", crate::shell_quote("echo 'hi'"));
        assert_eq!(with, json!({"type": "command", "command": then, "padding": 2}));
        assert_eq!(without, json!({"type": "command", "command": command}));
    }

    #[test]
    fn claude_settings_with_unreadable_hooks_fail_the_launch() {
        // Setup
        let mut settings = object(&json!({"hooks": {"PreToolUse": "everything"}}));

        // Execute
        let joined = EgregoreHooks::at("/bin/egregore", ALL_EVENTS).join_claude_settings(&mut settings);

        // Assert
        assert!(joined.is_err());
    }

    #[test]
    fn the_antigravity_hooks_replace_a_disabled_copy_and_keep_every_other_hook() {
        // Setup
        let lint = json!({"PostToolUse": [{"matcher": "run_command", "hooks": [{"command": "./lint.sh"}]}]});
        let mut hooks = object(&json!({"lint": lint, ANTIGRAVITY_HOOK_NAME: {"enabled": false}}));

        // Execute
        EgregoreHooks::at("/bin/egregore", ALL_EVENTS).join_antigravity_hooks(&mut hooks);

        // Assert
        let ours = &hooks[ANTIGRAVITY_HOOK_NAME];
        assert_eq!(hooks["lint"], lint);
        assert_eq!(ours["enabled"], true);
        assert_eq!(ours["SessionStart"][0]["command"], "'/bin/egregore' hook antigravity start");
        assert_eq!(
            ours["PreToolUse"][0]["matcher"],
            "write_file|write_to_file|replace_file_content|multi_replace_file_content|create_file|edit_file"
        );
        assert_eq!(command(&ours["PreToolUse"][0]), "'/bin/egregore' hook antigravity guard");
        assert_eq!(command(&ours["PreToolUse"][1]), "'/bin/egregore' hook antigravity secrets");
        assert_eq!(ours["PostToolUse"][0]["matcher"], "run_command");
        assert_eq!(command(&ours["PostToolUse"][0]), "'/bin/egregore' hook antigravity filter");
        assert_eq!(ours["Stop"][0]["command"], "'/bin/egregore' hook antigravity stop");
    }

    #[test]
    fn restricted_event_lists_register_only_the_secret_guard_and_the_output_filter_on_claude_and_agy() {
        // Setup
        let hooks = EgregoreHooks::at("/bin/egregore", SECRETS_AND_FILTER);
        let mut claude = Map::new();
        let mut agy = Map::new();

        // Execute
        hooks.join_claude_settings(&mut claude).expect("join");
        hooks.join_antigravity_hooks(&mut agy);

        // Assert
        let claude_events: Vec<_> = object(&claude["hooks"]).into_iter().map(|(event, _)| event).collect();
        assert_eq!(claude_events, ["PostToolUse", "PreToolUse"]);
        assert_eq!(claude["hooks"]["PreToolUse"].as_array().map(Vec::len), Some(1));
        assert_eq!(command(&claude["hooks"]["PreToolUse"][0]), "'/bin/egregore' hook claude secrets");
        assert_eq!(command(&claude["hooks"]["PostToolUse"][0]), "'/bin/egregore' hook claude filter");
        let agy_events: Vec<_> = object(&agy[ANTIGRAVITY_HOOK_NAME]).into_iter().map(|(event, _)| event).collect();
        assert_eq!(agy_events, ["PostToolUse", "PreToolUse", "enabled"]);
        assert_eq!(agy[ANTIGRAVITY_HOOK_NAME]["PreToolUse"].as_array().map(Vec::len), Some(1));
        assert_eq!(command(&agy[ANTIGRAVITY_HOOK_NAME]["PreToolUse"][0]), "'/bin/egregore' hook antigravity secrets");
        assert_eq!(command(&agy[ANTIGRAVITY_HOOK_NAME]["PostToolUse"][0]), "'/bin/egregore' hook antigravity filter");
    }

    #[test]
    fn pi_is_told_to_run_every_requested_hook_event() {
        // Setup
        let hooks_flag = |events: &[HookEvent]| {
            let flags = EgregoreHooks::at("/bin/egregore", events).pi_flags(Compaction::AtModelWindow);
            flags
                .into_iter()
                .map(|word| word.resolve(std::path::Path::new("/env")))
                .skip_while(|word| word != "--egregore-hooks")
                .nth(1)
        };

        // Execute
        let flags = [ALL_EVENTS, SECRETS_AND_FILTER].map(hooks_flag);

        // Assert
        assert_eq!(flags, [Some("start,guard,secrets,filter,stop".to_owned()), Some("secrets,filter".to_owned())]);
    }

    #[test]
    fn pi_is_told_where_to_compact_unless_it_compacts_at_the_model_window() {
        // Setup
        let limit_flag = |compaction: Compaction| {
            let words = EgregoreHooks::at("/bin/egregore", SECRETS_AND_FILTER).pi_flags(compaction);
            let flags: Vec<String> = words.into_iter().map(|word| word.resolve(std::path::Path::new("/env"))).collect();
            crate::flag_value(&flags, "--egregore-compact-at").map(str::to_owned)
        };

        // Execute
        let flags = [Compaction::At(250_000), Compaction::AtModelWindow].map(limit_flag);

        // Assert
        assert_eq!(flags, [Some("250000".to_owned()), None]);
    }
}
