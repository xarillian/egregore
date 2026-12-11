//! pi reads its environment from `--agent-dir`, a copy of its agent directory whose instructions, skills, prompt
//! templates, and MCP servers Egregore writes. Everything else, the user's packages and extensions included, links back
//! to the machine's: pi's hooks are extensions, and the baseline keeps every hook.

use std::path::Path;

use serde_json::Value;

use egregore_domain::environment::{PI_EXTENSIONS, PathKind};
use egregore_domain::error::Result;

use super::secret_guard::{PI_EXTENSION, PI_EXTENSION_ENTRY, SecretGuard};
use super::{Contents, LaunchPlan, Machine, Word, link_entries_except, mcp_servers_json, write_file, write_json};

/// Entries of pi's agent directory Egregore writes itself instead of linking.
const CONTEXT_BEARING: [&str; 8] =
    ["AGENTS.md", "CLAUDE.md", "SYSTEM.md", "APPEND_SYSTEM.md", "skills", "prompts", "mcp.json", PI_EXTENSION_ENTRY];

pub(super) fn write(
    staging: &Path,
    contents: &Contents<'_>,
    machine: &Machine,
    guard: &SecretGuard,
) -> Result<LaunchPlan> {
    link_entries_except(&machine.pi_agent_dir, staging, &CONTEXT_BEARING)?;
    let skills = contents.write_skills(&staging.join("skills"))?;
    contents.write_commands(&staging.join("prompts"))?;
    // pi's hooks are code, so there is no user hook to find the Herdr instructions in.
    let context = contents.context(&Value::Null, "pi", &contents.repo_files());
    write_file(&staging.join("context.md"), &context)?;
    write_json(&staging.join("mcp.json"), &mcp_servers_json(contents.mcp_servers(), "url", None))?;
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
    if contents.mcp_servers().is_empty() {
        flags.push(Word::plain("--no-mcp"));
    }
    let declared = contents.environment.declared.pi.as_ref().map(|pi| pi.extensions.as_slice()).unwrap_or_default();
    for extension in contents.manifest.existing_all(declared, PI_EXTENSIONS, PathKind::Any)? {
        flags.extend([Word::plain("-e"), Word::Plain(extension.display().to_string())]);
    }
    flags.extend(guard.pi_flags());
    Ok(LaunchPlan { prefix: Vec::new(), flags })
}
