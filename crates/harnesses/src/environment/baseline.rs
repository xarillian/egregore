//! What every agent receives whatever its manifest says: the workflow's own skills and the Herdr instructions.
//!
//! The skills are embedded from the repository's `skills/` tree, so every machine and managed repository gets the
//! same copy and `skills/` stays their single source.

/// One file of an embedded skill, its path relative to the skill directory.
pub(super) struct SkillFile {
    pub(super) path: &'static str,
    pub(super) content: &'static str,
    pub(super) executable: bool,
}

/// A skill compiled into the binary.
pub(super) struct BaselineSkill {
    pub(super) name: &'static str,
    pub(super) files: &'static [SkillFile],
}

macro_rules! skill_md {
    ($name:literal) => {
        SkillFile {
            path: "SKILL.md",
            content: include_str!(concat!("../../../../skills/", $name, "/SKILL.md")),
            executable: false,
        }
    };
}

/// `mending`, plus every skill Egregore's prompts tell an agent to follow and every skill those name in turn.
pub(super) const BASELINE_SKILLS: &[BaselineSkill] = &[
    BaselineSkill {
        name: "mending",
        files: &[
            skill_md!("mending"),
            SkillFile {
                path: "scripts/mending.sh",
                content: include_str!("../../../../skills/mending/scripts/mending.sh"),
                executable: true,
            },
        ],
    },
    BaselineSkill { name: "implementation-flow", files: &[skill_md!("implementation-flow")] },
    BaselineSkill { name: "commit-standards", files: &[skill_md!("commit-standards")] },
    BaselineSkill { name: "pr-authoring", files: &[skill_md!("pr-authoring")] },
    BaselineSkill { name: "issue-authoring", files: &[skill_md!("issue-authoring")] },
    BaselineSkill { name: "branch-standards", files: &[skill_md!("branch-standards")] },
    BaselineSkill { name: "humanize", files: &[skill_md!("humanize")] },
    BaselineSkill { name: "humanize-technical", files: &[skill_md!("humanize-technical")] },
];

const HERDR_INSTRUCTIONS: &str = include_str!("prompts/herdr_instructions.md");

/// Returns the Herdr instructions, with sub-agent examples that start `program`.
pub(super) fn herdr_instructions(program: &str) -> String {
    HERDR_INSTRUCTIONS.replace("{{program}}", program)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    use super::{BASELINE_SKILLS, herdr_instructions};

    fn repo_root() -> &'static Path {
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
    }

    fn backticked_words(text: &str) -> impl Iterator<Item = &str> {
        text.split('`').skip(1).step_by(2)
    }

    fn collect_markdown_files(dir: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                collect_markdown_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                out.push(fs::read_to_string(path).expect("prompt"));
            }
        }
    }

    #[test]
    fn every_skill_an_engine_prompt_or_a_baseline_skill_names_is_in_the_baseline() {
        let root = repo_root();
        let repo_skills: BTreeSet<String> = fs::read_dir(root.join("skills"))
            .expect("skills dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        let baseline: BTreeSet<&str> = BASELINE_SKILLS.iter().map(|skill| skill.name).collect();
        let mut texts: Vec<String> = Vec::new();
        collect_markdown_files(&root.join("crates/engine/src"), &mut texts);
        texts.extend(BASELINE_SKILLS.iter().flat_map(|skill| skill.files.iter().map(|file| file.content.to_owned())));

        let named: BTreeSet<&str> =
            texts.iter().flat_map(|text| backticked_words(text)).filter(|word| repo_skills.contains(*word)).collect();

        let missing: Vec<&&str> = named.iter().filter(|name| !baseline.contains(**name)).collect();
        assert!(missing.is_empty(), "named by a prompt or baseline skill but not baseline: {missing:?}");
    }

    #[test]
    fn the_herdr_instructions_address_the_agents_own_terminal_and_start_the_harness() {
        let text = herdr_instructions("agy -i");

        assert!(text.contains("hc send $HC_TERMINAL_ID"), "{text}");
        assert!(text.contains("agy -i \""), "{text}");
        assert!(!text.contains("{{"), "{text}");
    }
}
