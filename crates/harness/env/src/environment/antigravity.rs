//! Antigravity reads its environment from `ANTIGRAVITY_CONFIG_REL_DIR`, a copy of `~/.gemini` whose instructions,
//! skills, MCP servers, and plugins Egregore writes and whose sign-in and history link back to the machine's. The MCP
//! servers are the machine's own that the role names, with the role's own added.

use std::path::Path;

use serde_json::Value;

use egregore_contracts::error::{Error, Result};
use egregore_harness_core::HarnessKind;
use egregore_harness_core::environment::{ANTIGRAVITY_HOOKS, PathKind};

use super::egregore_hooks::EgregoreHooks;
use super::{
    Contents, LaunchPlan, Machine, Word, file_name, link_entries_except, merge_into, read_json_object, write_file,
    write_json, write_owner_only_json,
};
use crate::COMPACT_AT_TOKENS;

/// Entries of `~/.gemini` Egregore writes itself instead of linking.
const CONTEXT_BEARING_ROOT: [&str; 4] = ["AGENTS.md", "GEMINI.md", "config", "context"];
/// Entries of `~/.gemini/config` Egregore writes itself instead of linking.
const CONTEXT_BEARING_CONFIG: [&str; 4] = ["skills", "mcp_config.json", "hooks.json", "config.json"];

pub(super) fn write(
    staging: &Path,
    contents: &Contents<'_>,
    machine: &Machine,
    egregore_hooks: &EgregoreHooks,
) -> Result<LaunchPlan> {
    let config = staging.join("config");
    link_entries_except(&machine.gemini_dir, staging, &CONTEXT_BEARING_ROOT)?;
    link_entries_except(&machine.gemini_dir.join("config"), &config, &CONTEXT_BEARING_CONFIG)?;

    let skills = config.join("skills");
    contents.write_skills(&skills)?;
    write_commands_as_skills(contents, &skills)?;

    let mut hooks = hooks(contents, machine)?;
    // agy reads the workspace's AGENTS.md itself, so only a CLAUDE.md the repository has instead needs passing on.
    let repo_files: Vec<_> =
        if contents.agents_md.is_some() { Vec::new() } else { contents.claude_md.iter().collect() };
    let instructions = contents.context(&Value::Object(hooks.clone()), HarnessKind::Antigravity, &repo_files);
    let flags = if contents.extra_context.is_some() {
        // Pass an isolated directory holding only AGENTS.md via --add-dir because agy 1.5.32 ignores ANTIGRAVITY_CONFIG_REL_DIR.
        write_file(&staging.join("context/AGENTS.md"), &instructions)?;
        std::os::unix::fs::symlink("context/AGENTS.md", staging.join("AGENTS.md"))?;
        vec![Word::plain("--add-dir"), Word::entry("context")]
    } else {
        write_file(&staging.join("AGENTS.md"), &instructions)?;
        Vec::new()
    };
    egregore_hooks.join_antigravity_hooks(&mut hooks);
    write_json(&config.join("hooks.json"), &Value::Object(hooks))?;
    write_json(&config.join("config.json"), &config_json(contents, machine)?)?;
    let mcp = contents.mcp_config(&machine.gemini_dir.join("config/mcp_config.json"), "serverUrl", None)?;
    write_owner_only_json(&config.join("mcp_config.json"), &mcp)?;

    Ok(LaunchPlan {
        prefix: vec![
            Word::plain("env"),
            Word::dir("ANTIGRAVITY_CONFIG_REL_DIR="),
            Word::Plain(format!("AGY_CLI_AUTO_COMPACT_OVERRIDE={COMPACT_AT_TOKENS}")),
        ],
        flags,
    })
}

/// Returns the user's hooks with the role's hooks file merged over them.
fn hooks(contents: &Contents<'_>, machine: &Machine) -> Result<serde_json::Map<String, Value>> {
    let mut hooks = read_json_object(&machine.gemini_dir.join("config/hooks.json"))?;
    let declared = contents.spec.declared.antigravity.as_ref().map_or(&[][..], |agy| agy.hooks.as_slice());
    for path in contents.manifest.existing_all(declared, ANTIGRAVITY_HOOKS, PathKind::File)? {
        merge_into(&mut hooks, &read_json_object(&path)?);
    }
    Ok(hooks)
}

/// Returns the user's `config.json` without its plugins, under the role's antigravity settings.
fn config_json(contents: &Contents<'_>, machine: &Machine) -> Result<Value> {
    let mut config = read_json_object(&machine.gemini_dir.join("config/config.json"))?;
    config.remove("plugins");
    if let Some(agy) = &contents.spec.declared.antigravity {
        merge_into(&mut config, &agy.settings);
    }
    Ok(Value::Object(config))
}

/// Writes each command as a skill named after its file, the form Antigravity loads commands in.
fn write_commands_as_skills(contents: &Contents<'_>, skills: &Path) -> Result<()> {
    for source in &contents.commands {
        let file = file_name(source)?;
        let name = file.strip_suffix(".md").unwrap_or(&file);
        let skill = skills.join(name);
        if skill.exists() {
            return Err(Error::Config(format!(
                "command {} would replace the skill {name}: Antigravity takes commands as skills",
                source.display()
            )));
        }
        let text = std::fs::read_to_string(source)?;
        write_file(&skill.join("SKILL.md"), &named_skill(name, &text))?;
    }
    Ok(())
}

/// Returns `command` with `name` in its front matter, adding front matter when it has none.
fn named_skill(name: &str, command: &str) -> String {
    match command.strip_prefix("---\n") {
        Some(rest) if rest.lines().take_while(|line| *line != "---").any(|line| line.starts_with("name:")) => {
            command.to_owned()
        }
        Some(rest) => format!("---\nname: {name}\n{rest}"),
        None => format!("---\nname: {name}\n---\n\n{command}"),
    }
}

#[cfg(test)]
mod tests {
    use super::named_skill;

    #[test]
    fn a_command_gains_its_name_in_front_matter() {
        // Setup
        let commands = ["---\ndescription: d\n---\nBody", "Body", "---\nname: other\n---\nBody"];

        // Execute
        let skills = commands.map(|command| named_skill("mend", command));

        // Assert
        assert_eq!(
            skills,
            [
                "---\nname: mend\ndescription: d\n---\nBody",
                "---\nname: mend\n---\n\nBody",
                "---\nname: other\n---\nBody"
            ]
        );
    }
}
