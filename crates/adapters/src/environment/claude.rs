//! Claude Code reads its environment through flags: user and project setting sources off, Egregore's settings,
//! a plugin holding the skills and commands, a strict MCP config, and an appended system prompt file.

use serde_json::Value;

use egregore_domain::error::Result;

use super::{
    Contents, LaunchEnvironment, Machine, Site, mcp_servers_json, merge_into, read_json_object, write_file, write_json,
};

/// User settings keys that put plugins into context. Hooks stay: they are baseline.
const CONTEXT_BEARING_SETTINGS: [&str; 3] = ["enabledPlugins", "extraKnownMarketplaces", "pluginConfigs"];

const PLUGIN_MANIFEST: &str = r#"{"name":"egregore","description":"Skills and commands Egregore gives this agent"}"#;

pub(super) fn write(site: &Site<'_>, contents: &Contents<'_>, machine: &Machine) -> Result<LaunchEnvironment> {
    let plugin = site.staging.join("plugin");
    write_file(&plugin.join(".claude-plugin/plugin.json"), PLUGIN_MANIFEST)?;
    contents.write_skills(&plugin.join("skills"))?;
    contents.write_commands(&plugin.join("commands"))?;

    let settings = settings(contents, machine)?;
    // With the user and project setting sources off, Claude reads neither CLAUDE.md nor AGENTS.md itself.
    let context = contents.context(settings.get("hooks").unwrap_or(&Value::Null), "claude", &contents.repo_files());
    write_file(&site.staging.join("context.md"), &context)?;
    write_json(&site.staging.join("settings.json"), &Value::Object(settings))?;
    write_json(&site.staging.join("mcp.json"), &mcp_servers_json(contents.mcp_servers(), "url", Some("http")))?;

    Ok(LaunchEnvironment {
        prefix: Vec::new(),
        flags: vec![
            "--setting-sources".to_owned(),
            String::new(),
            "--settings".to_owned(),
            site.final_path("settings.json"),
            "--plugin-dir".to_owned(),
            site.final_path("plugin"),
            "--strict-mcp-config".to_owned(),
            "--mcp-config".to_owned(),
            site.final_path("mcp.json"),
            "--append-system-prompt-file".to_owned(),
            site.final_path("context.md"),
        ],
    })
}

/// Returns the user's settings without plugins, with auto memory off and Claude's trailers suppressed, under the
/// role's own claude settings.
fn settings(contents: &Contents<'_>, machine: &Machine) -> Result<serde_json::Map<String, Value>> {
    let mut settings = read_json_object(&machine.claude_dir.join("settings.json"))?;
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
