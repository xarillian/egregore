//! Claude Code reads its environment through flags: user and project setting sources off, Egregore's settings,
//! a plugin holding the skills and commands, an MCP config, and an appended system prompt file. With the user setting
//! source off, Claude Code skips the user's MCP servers in `.claude.json`, so the MCP config carries them, and they keep
//! the user's sign-in.

use std::path::Path;

use serde_json::Value;

use egregore_domain::error::{Error, Result};

use super::egregore_hooks::EgregoreHooks;
use super::tools::removed_tools;
use super::{
    Contents, Harness, LaunchPlan, Machine, Word, merge_into, read_json_object, write_file, write_json,
    write_owner_only_json,
};

/// User settings keys that put plugins into context. Hooks stay: they are baseline.
const CONTEXT_BEARING_SETTINGS: [&str; 3] = ["enabledPlugins", "extraKnownMarketplaces", "pluginConfigs"];

const PLUGIN_MANIFEST: &str = r#"{"name":"egregore","description":"Skills and commands Egregore gives this agent"}"#;

pub(super) fn write(
    staging: &Path,
    contents: &Contents<'_>,
    machine: &Machine,
    hooks: &EgregoreHooks,
) -> Result<LaunchPlan> {
    let plugin = staging.join("plugin");
    write_file(&plugin.join(".claude-plugin/plugin.json"), PLUGIN_MANIFEST)?;
    contents.write_skills(&plugin.join("skills"))?;
    contents.write_commands(&plugin.join("commands"))?;

    let mut settings = settings(contents, machine)?;
    // With the user and project setting sources off, Claude reads neither CLAUDE.md nor AGENTS.md itself.
    let context = contents.context(settings.get("hooks").unwrap_or(&Value::Null), "claude", &contents.repo_files());
    hooks.join_claude_settings(&mut settings)?;
    deny_excluded_mcp_servers(contents, &mut settings)?;
    write_file(&staging.join("context.md"), &context)?;
    write_json(&staging.join("settings.json"), &Value::Object(settings))?;
    write_owner_only_json(&staging.join("mcp.json"), &contents.mcp_config(&machine.claude_json, "url", Some("http"))?)?;

    let mut flags = vec![
        Word::plain("--setting-sources"),
        Word::plain(""),
        Word::plain("--settings"),
        Word::entry("settings.json"),
        Word::plain("--plugin-dir"),
        Word::entry("plugin"),
        Word::plain("--mcp-config"),
        Word::entry("mcp.json"),
        Word::plain("--append-system-prompt-file"),
        Word::entry("context.md"),
    ];
    let removed = removed_tools(contents.environment.role, Harness::Claude);
    if !removed.is_empty() {
        // One comma-joined word: `--disallowedTools` is variadic, so separate words could take in the next argument.
        flags.extend([Word::plain("--disallowedTools"), Word::Plain(removed.join(","))]);
    }
    Ok(LaunchPlan { prefix: Vec::new(), flags })
}

/// Denies the tools of each MCP server the role excludes. The MCP config already leaves out the servers in
/// `.claude.json`, and the rule also reaches servers the user's account connects, such as `claude.ai Linear`.
fn deny_excluded_mcp_servers(contents: &Contents<'_>, settings: &mut serde_json::Map<String, Value>) -> Result<()> {
    let excluded = &contents.environment.declared.exclude_mcp_servers;
    if excluded.is_empty() {
        return Ok(());
    }
    let permissions = settings.entry("permissions").or_insert_with(|| serde_json::json!({}));
    let Value::Object(permissions) = permissions else {
        return Err(Error::Config("Claude Code settings hold `permissions` that are not an object".to_owned()));
    };
    let deny = permissions.entry("deny").or_insert_with(|| serde_json::json!([]));
    let Value::Array(deny) = deny else {
        return Err(Error::Config("Claude Code settings hold `permissions.deny` that is not a list".to_owned()));
    };
    deny.extend(excluded.iter().map(|name| Value::String(format!("mcp__{name}"))));
    Ok(())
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
