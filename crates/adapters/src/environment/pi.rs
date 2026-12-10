//! pi reads its environment from `--agent-dir`, a copy of its agent directory whose instructions, skills, prompt
//! templates, and MCP servers Egregore writes. Everything else, the user's packages and extensions included, links back
//! to the machine's: pi's hooks are extensions, and the baseline keeps every hook.

use serde_json::Value;

use egregore_domain::environment::{PI_EXTENSIONS, PathKind};
use egregore_domain::error::Result;

use super::{
    Contents, LaunchEnvironment, Machine, Site, link_entries_except, mcp_servers_json, write_file, write_json,
};

/// Entries of pi's agent directory Egregore writes itself instead of linking.
const CONTEXT_BEARING: [&str; 7] =
    ["AGENTS.md", "CLAUDE.md", "SYSTEM.md", "APPEND_SYSTEM.md", "skills", "prompts", "mcp.json"];

pub(super) fn write(site: &Site<'_>, contents: &Contents<'_>, machine: &Machine) -> Result<LaunchEnvironment> {
    link_entries_except(&machine.pi_agent_dir, site.staging, &CONTEXT_BEARING)?;
    let skills = contents.write_skills(&site.staging.join("skills"))?;
    contents.write_commands(&site.staging.join("prompts"))?;
    // pi's hooks are code, so there is no user hook to find the Herdr instructions in.
    let context = contents.context(&Value::Null, "pi", &contents.repo_files());
    write_file(&site.staging.join("context.md"), &context)?;
    write_json(&site.staging.join("mcp.json"), &mcp_servers_json(contents.mcp_servers(), "url", None))?;

    let mut flags = vec!["--agent-dir".to_owned(), site.dir.display().to_string(), "--no-skills".to_owned()];
    for name in &skills {
        flags.extend(["--skill".to_owned(), site.final_path(&format!("skills/{name}"))]);
    }
    flags.extend([
        "--no-context-files".to_owned(),
        "--append-system-prompt".to_owned(),
        site.final_path("context.md"),
        "--no-prompt-templates".to_owned(),
    ]);
    if !contents.commands.is_empty() {
        flags.extend(["--prompt-template".to_owned(), site.final_path("prompts")]);
    }
    if contents.mcp_servers().is_empty() {
        flags.push("--no-mcp".to_owned());
    }
    let declared = contents.environment.declared.pi.as_ref().map(|pi| pi.extensions.as_slice()).unwrap_or_default();
    for extension in contents.manifest.existing_all(declared, PI_EXTENSIONS, PathKind::Any)? {
        flags.extend(["-e".to_owned(), extension.display().to_string()]);
    }
    Ok(LaunchEnvironment { prefix: Vec::new(), flags })
}
