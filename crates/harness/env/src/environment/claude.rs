//! Claude Code reads its environment through flags: user and project setting sources off, Egregore's settings,
//! a plugin holding the skills and commands, an MCP config, and an appended system prompt file. With the user setting
//! source off, Claude Code skips the user's MCP servers in `.claude.json`, so the MCP config carries the ones the role
//! names, and they keep the user's sign-in. The connectors of the user's claude.ai account are off on every launch: a
//! role reaches one only as a server in `.claude.json` that it names.

use std::path::Path;

use serde_json::Value;

use egregore_contracts::error::Result;
use egregore_contracts::model_attribution::ModelAttribution;
use egregore_harness_core::HarnessKind;

use super::code_intelligence;
use super::egregore_hooks::EgregoreHooks;
use super::tools::removal_flags;
use super::{
    Contents, LaunchPlan, Machine, Word, merge_into, read_json_object, write_file, write_json, write_owner_only_json,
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
    let context =
        contents.context(settings.get("hooks").unwrap_or(&Value::Null), HarnessKind::Claude, &contents.repo_files());
    hooks.join_claude_settings(&mut settings)?;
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
    flags.extend(removal_flags(&contents.spec.removed_tools, HarnessKind::Claude));
    Ok(LaunchPlan { prefix: Vec::new(), flags })
}

/// Returns the user's settings and then the repository's, without the user's plugins, with the code intelligence plugins
/// the repository's languages call for and auto memory off, under the role's own claude settings, with account
/// connectors off whatever any of them says. While the role's `model_attribution` is off, Claude's trailers are
/// suppressed whatever any of them says too. The role's `enabledPlugins` merge entry by entry, so a role turns one
/// detected plugin off and keeps the rest.
fn settings(contents: &Contents<'_>, machine: &Machine) -> Result<serde_json::Map<String, Value>> {
    let mut settings = read_json_object(&machine.claude_dir.join("settings.json"))?;
    // The repository's own settings would load through the project and local sources that are switched off.
    if let Some(root) = contents.spec.repo_root.as_deref() {
        for name in ["settings.json", "settings.local.json"] {
            merge_into(&mut settings, &read_json_object(&root.join(".claude").join(name))?);
        }
    }
    for key in CONTEXT_BEARING_SETTINGS {
        settings.remove(key);
    }
    if let Some(root) = contents.spec.repo_root.as_deref() {
        let plugins = code_intelligence::plugins(contents.spec.code_intelligence, root)?;
        if !plugins.is_empty() {
            let enabled = plugins.into_iter().map(|plugin| (plugin.to_owned(), Value::Bool(true))).collect();
            settings.insert("enabledPlugins".to_owned(), Value::Object(enabled));
        }
    }
    // Auto memory loads the user's MEMORY.md files into context.
    settings.insert("autoMemoryEnabled".to_owned(), Value::Bool(false));
    if let Some(claude) = &contents.spec.declared.claude {
        merge_into(&mut settings, &claude.settings);
    }
    // Blank Claude Code's own trailers last, so that neither the user's nor the role's settings turn them back on.
    if contents.spec.declared.model_attribution() == ModelAttribution::Refused {
        settings.insert("attribution".to_owned(), serde_json::json!({ "commit": "", "pr": "" }));
    }
    settings.insert("disableClaudeAiConnectors".to_owned(), Value::Bool(true));
    Ok(settings)
}
