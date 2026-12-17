//! pi reads its environment from `--agent-dir`, a copy of its agent directory whose instructions, skills, prompt
//! templates, and MCP servers Egregore writes. The MCP servers are the machine's own with the role's added, less the
//! ones the role excludes. Everything else, the user's packages and extensions included, links back
//! to the machine's: pi's hooks are extensions, and the baseline keeps every hook.

use std::path::Path;

use serde_json::Value;

use egregore_domain::environment::{PI_EXTENSIONS, PathKind};
use egregore_domain::error::Result;

use super::egregore_hooks::{EgregoreHooks, PI_EXTENSION, PI_EXTENSION_ENTRY};
use super::tools::removed_tools;
use super::{Contents, Harness, LaunchPlan, Machine, Word, link_entries_except, write_file, write_owner_only_json};

/// Entries of pi's agent directory Egregore writes itself instead of linking.
const CONTEXT_BEARING: [&str; 8] =
    ["AGENTS.md", "CLAUDE.md", "SYSTEM.md", "APPEND_SYSTEM.md", "skills", "prompts", "mcp.json", PI_EXTENSION_ENTRY];

pub(super) fn write(
    staging: &Path,
    contents: &Contents<'_>,
    machine: &Machine,
    hooks: &EgregoreHooks,
) -> Result<LaunchPlan> {
    link_entries_except(&machine.pi_agent_dir, staging, &CONTEXT_BEARING)?;
    let skills = contents.write_skills(&staging.join("skills"))?;
    contents.write_commands(&staging.join("prompts"))?;
    // pi's hooks are code, so there is no user hook to find the Herdr instructions in.
    let context = contents.context(&Value::Null, "pi", &contents.repo_files());
    write_file(&staging.join("context.md"), &context)?;
    let mcp = contents.mcp_config(&machine.pi_agent_dir.join("mcp.json"), "url", None)?;
    let no_mcp = mcp["mcpServers"].as_object().is_none_or(serde_json::Map::is_empty);
    write_owner_only_json(&staging.join("mcp.json"), &mcp)?;
    write_file(&staging.join(PI_EXTENSION_ENTRY), PI_EXTENSION)?;

    let mut flags = vec![Word::plain("--agent-dir"), Word::dir(""), Word::plain("--no-skills")];
    for name in &skills {
        flags.extend([Word::plain("--skill"), Word::entry(format!("skills/{name}"))]);
    }
    flags.extend([
        Word::plain("--no-context-files"),
        Word::plain("--append-system-prompt"),
        Word::entry("context.md"),
        Word::plain("--no-prompt-templates"),
    ]);
    if !contents.commands.is_empty() {
        flags.extend([Word::plain("--prompt-template"), Word::entry("prompts")]);
    }
    if no_mcp {
        flags.push(Word::plain("--no-mcp"));
    }
    let removed = removed_tools(contents.environment.role, Harness::Pi);
    if !removed.is_empty() {
        flags.extend([Word::plain("--exclude-tools"), Word::Plain(removed.join(","))]);
    }
    let declared = contents.environment.declared.pi.as_ref().map(|pi| pi.extensions.as_slice()).unwrap_or_default();
    for extension in contents.manifest.existing_all(declared, PI_EXTENSIONS, PathKind::Any)? {
        flags.extend([Word::plain("-e"), Word::Plain(extension.display().to_string())]);
    }
    flags.extend(hooks.pi_flags());
    Ok(LaunchPlan { prefix: Vec::new(), flags })
}
