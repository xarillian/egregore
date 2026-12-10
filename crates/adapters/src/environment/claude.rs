//! Claude Code reads its environment through flags: user and project setting sources off, Egregore's settings,
//! a plugin holding the skills and commands, a strict MCP config, and an appended system prompt file.

use std::path::Path;

use serde_json::Value;

use egregore_domain::error::Result;

use super::secret_guard::SecretGuard;
use super::{
    Contents, LaunchPlan, Machine, Word, mcp_servers_json, merge_into, read_json_object, write_file, write_json,
};

/// User settings keys that put plugins into context. Hooks stay: they are baseline.
const CONTEXT_BEARING_SETTINGS: [&str; 3] = ["enabledPlugins", "extraKnownMarketplaces", "pluginConfigs"];

const PLUGIN_MANIFEST: &str = r#"{"name":"egregore","description":"Skills and commands Egregore gives this agent"}"#;

pub(super) fn write(
    staging: &Path,
    contents: &Contents<'_>,
    machine: &Machine,
    guard: &SecretGuard,
) -> Result<LaunchPlan> {
    let plugin = staging.join("plugin");
    write_file(&plugin.join(".claude-plugin/plugin.json"), PLUGIN_MANIFEST)?;
    contents.write_skills(&plugin.join("skills"))?;
    contents.write_commands(&plugin.join("commands"))?;

    let mut settings = settings(contents, machine)?;
    // With the user and project setting sources off, Claude reads neither CLAUDE.md nor AGENTS.md itself.
    let context = contents.context(settings.get("hooks").unwrap_or(&Value::Null), "claude", &contents.repo_files());
    guard.join_claude_settings(&mut settings)?;
    write_file(&staging.join("context.md"), &context)?;
    write_json(&staging.join("settings.json"), &Value::Object(settings))?;
    write_json(&staging.join("mcp.json"), &mcp_servers_json(contents.mcp_servers(), "url", Some("http")))?;

    Ok(LaunchPlan {
        prefix: Vec::new(),
        flags: vec![
            Word::plain("--setting-sources"),
            Word::plain(""),
            Word::plain("--settings"),
            Word::entry("settings.json"),
            Word::plain("--plugin-dir"),
            Word::entry("plugin"),
            Word::plain("--strict-mcp-config"),
            Word::plain("--mcp-config"),
            Word::entry("mcp.json"),
            Word::plain("--append-system-prompt-file"),
            Word::entry("context.md"),
        ],
    })
}

/// Returns the user's settings and then the repository's, without plugins, with auto memory off and Claude's trailers suppressed, under the
/// role's own claude settings.
fn settings(contents: &Contents<'_>, machine: &Machine) -> Result<serde_json::Map<String, Value>> {
    let mut settings = read_json_object(&machine.claude_dir.join("settings.json"))?;
    // The repository's own settings would load through the project and local sources that are switched off.
    if let Some(root) = contents.environment.repo_root.as_deref() {
        for name in ["settings.json", "settings.local.json"] {
            merge_into(&mut settings, &read_json_object(&root.join(".claude").join(name))?);
        }
    }
    for key in CONTEXT_BEARING_SETTINGS {
        settings.remove(key);
    }
    // Auto memory loads the user's MEMORY.md files into context.
    settings.insert("autoMemoryEnabled".to_owned(), Value::Bool(false));
    // Egregore's attribution rules forbid the Co-Authored-By trailer, so every role gets this whatever the user set.
    settings.insert("attribution".to_owned(), serde_json::json!({ "commit": "", "pr": "" }));
    if let Some(claude) = &contents.environment.declared.claude {
        merge_into(&mut settings, &claude.settings);
    }
    Ok(settings)
}
