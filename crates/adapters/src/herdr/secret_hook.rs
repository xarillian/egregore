//! Gives every agent Egregore launches the secret guard, `egregore hook <harness> secrets` before each tool call, in the
//! form each harness takes it.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use egregore_domain::error::{Error, Result};

use super::harness::{shell_quote, write_if_changed};
use crate::xdg_path;

/// Pi extension that sends each tool call to the guard and blocks the call when the guard refuses or fails.
const PI_EXTENSION: &str = include_str!("pi_secret_guard.ts");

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
    pub(super) fn for_running_binary() -> Result<Self> {
        Ok(Self { bin: env::current_exe()? })
    }

    #[cfg(test)]
    pub(super) fn at(bin: &str) -> Self {
        Self { bin: PathBuf::from(bin) }
    }

    /// Returns Claude Code settings that run the guard before every tool call. `disableAllHooks` is false because a
    /// managed repository's `.claude/settings.json` can set it true, and settings passed by flag outrank it.
    pub(super) fn claude_settings(&self) -> Map<String, Value> {
        let mut settings = Map::new();
        settings.insert("disableAllHooks".to_owned(), Value::Bool(false));
        settings.insert("hooks".to_owned(), json!({ "PreToolUse": [self.matching_every_tool("*", "claude")] }));
        settings
    }

    /// Returns the pi flags that load the guard's extension from `extension` and tell it which binary to run.
    pub(super) fn pi_flags(&self, extension: &Path) -> [String; 4] {
        ["-e".to_owned(), extension.display().to_string(), "--egregore-bin".to_owned(), self.bin.display().to_string()]
    }

    /// Adds the guard to agy's global hooks file, which every agy session reads, leaving every other hook there as
    /// it was.
    pub(super) fn install_for_antigravity(&self) -> Result<()> {
        upsert_named_hook(&antigravity_hooks_file()?, ANTIGRAVITY_HOOK_NAME, &self.antigravity_hook())
    }

    fn antigravity_hook(&self) -> Value {
        json!({ "enabled": true, "PreToolUse": [self.matching_every_tool("*", "antigravity")] })
    }

    fn matching_every_tool(&self, matcher: &str, harness: &str) -> Value {
        let command = format!("{} hook {harness} secrets", shell_quote(&self.bin.display().to_string()));
        json!({ "matcher": matcher, "hooks": [{ "type": "command", "command": command, "timeout": TIMEOUT_SECS }] })
    }
}

/// Writes the pi guard extension under the state directory, unless the copy there already matches.
pub(super) fn install_pi_extension() -> Result<PathBuf> {
    let path = xdg_path("XDG_STATE_HOME", &[".local", "state"], "pi/secret-guard.ts", "the pi secret guard extension")?;
    write_if_changed(&path, PI_EXTENSION)?;
    Ok(path)
}

/// Returns agy's global hooks file: `config/hooks.json` under `$ANTIGRAVITY_CONFIG_REL_DIR` (relative to `HOME`)
/// or under `~/.gemini`.
fn antigravity_hooks_file() -> Result<PathBuf> {
    let home = env::var("HOME").map_err(|err| Error::Config(format!("HOME is not set for agy's hooks file: {err}")))?;
    let root = match env::var("ANTIGRAVITY_CONFIG_REL_DIR") {
        Ok(dir) if !dir.is_empty() => Path::new(&home).join(dir),
        Ok(_) | Err(_) => Path::new(&home).join(".gemini"),
    };
    Ok(root.join("config").join("hooks.json"))
}

/// Sets `name` to `hook` in the JSON object at `path`, replacing the file in one rename, unless it already holds it.
fn upsert_named_hook(path: &Path, name: &str, hook: &Value) -> Result<()> {
    let mut hooks = read_hooks(path)?;
    if hooks.get(name) == Some(hook) {
        return Ok(());
    }
    hooks.insert(name.to_owned(), hook.clone());
    let text = serde_json::to_string_pretty(&Value::Object(hooks))
        .map_err(|err| Error::Config(format!("cannot write {}: {err}", path.display())))?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let staged = path.with_extension("json.egregore-tmp");
    fs::write(&staged, format!("{text}\n"))?;
    fs::rename(&staged, path)?;
    Ok(())
}

fn read_hooks(path: &Path) -> Result<Map<String, Value>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(err) => return Err(err.into()),
    };
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str(&raw) {
        Ok(Value::Object(hooks)) => Ok(hooks),
        Ok(_) => {
            Err(Error::Config(format!("{} is not a JSON object, so the secret guard cannot join it", path.display())))
        }
        Err(err) => Err(Error::Config(format!(
            "{} is not valid JSON, so the secret guard cannot join it: {err}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::{Value, json};

    use super::{ANTIGRAVITY_HOOK_NAME, PI_EXTENSION, SecretGuard, upsert_named_hook, write_if_changed};

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-secret-hook-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        dir
    }

    #[test]
    fn claude_settings_run_the_guard_on_every_tool_and_keep_hooks_on() {
        let settings = Value::Object(SecretGuard::at("/opt/egregore bin/egregore").claude_settings());

        assert_eq!(settings["disableAllHooks"], false);
        let entry = &settings["hooks"]["PreToolUse"][0];
        assert_eq!(entry["matcher"], "*");
        assert_eq!(entry["hooks"][0]["command"], "'/opt/egregore bin/egregore' hook claude secrets");
        assert_eq!(entry["hooks"][0]["timeout"], 30);
    }

    #[test]
    fn the_antigravity_hook_joins_a_hooks_file_and_keeps_every_other_hook() {
        let dir = scratch("agy");
        let path = dir.join("config/hooks.json");
        let theirs =
            json!({"lint": {"PostToolUse": [{"matcher": "run_command", "hooks": [{"command": "./lint.sh"}]}]}});
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(&path, theirs.to_string()).expect("write");
        let hook = SecretGuard::at("/bin/egregore").antigravity_hook();

        upsert_named_hook(&path, ANTIGRAVITY_HOOK_NAME, &hook).expect("upsert");
        let first = fs::read_to_string(&path).expect("read");
        upsert_named_hook(&path, ANTIGRAVITY_HOOK_NAME, &hook).expect("again");

        let written: Value = serde_json::from_str(&first).expect("json");
        assert_eq!(written["lint"], theirs["lint"]);
        assert_eq!(
            written[ANTIGRAVITY_HOOK_NAME]["PreToolUse"][0]["hooks"][0]["command"],
            "'/bin/egregore' hook antigravity secrets"
        );
        assert_eq!(written[ANTIGRAVITY_HOOK_NAME]["enabled"], true);
        assert_eq!(fs::read_to_string(&path).expect("read"), first, "a second launch changes nothing");
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn the_antigravity_hook_replaces_a_disabled_copy_of_itself() {
        let dir = scratch("agy-disabled");
        let path = dir.join("hooks.json");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(&path, json!({ANTIGRAVITY_HOOK_NAME: {"enabled": false}}).to_string()).expect("write");

        upsert_named_hook(&path, ANTIGRAVITY_HOOK_NAME, &SecretGuard::at("/bin/egregore").antigravity_hook())
            .expect("upsert");

        let written: Value = serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(written[ANTIGRAVITY_HOOK_NAME]["enabled"], true);
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn a_hooks_file_that_is_not_json_is_left_alone_and_the_launch_fails() {
        let dir = scratch("agy-broken");
        let path = dir.join("hooks.json");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(&path, "{ not json").expect("write");

        assert!(upsert_named_hook(&path, ANTIGRAVITY_HOOK_NAME, &json!({})).is_err());
        assert_eq!(fs::read_to_string(&path).expect("read"), "{ not json");
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn the_installed_pi_extension_matches_the_embedded_one() {
        let dir = scratch("pi");
        let path = dir.join("pi/secret-guard.ts");

        write_if_changed(&path, PI_EXTENSION).expect("install");

        assert_eq!(fs::read_to_string(&path).expect("read"), PI_EXTENSION);
        drop(fs::remove_dir_all(&dir));
    }
}
