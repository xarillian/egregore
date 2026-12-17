//! What an agent receives whatever its manifest says: the workflow skills its role's prompts name, and the Herdr
//! instructions.
//!
//! The skills are embedded from the repository's `skills/` tree, so every machine and managed repository gets the
//! same copy and `skills/` stays their single source.

use egregore_domain::daemon::roles::Role;

/// One file of an embedded skill, its path relative to the skill directory.
pub(super) struct SkillFile {
    pub(super) path: &'static str,
    pub(super) content: &'static str,
    pub(super) executable: bool,
}

/// A skill compiled into the binary, and the roles that receive it.
pub(super) struct BaselineSkill {
    pub(super) name: &'static str,
    pub(super) files: &'static [SkillFile],
    roles: &'static [Role],
}

const EVERY_ROLE: &[Role] = &Role::ALL;
const IMPLEMENTATION: &[Role] = &[Role::Implementation];

macro_rules! skill_md {
    ($name:literal) => {
        SkillFile {
            path: "SKILL.md",
            content: include_str!(concat!("../../../../skills/", $name, "/SKILL.md")),
            executable: false,
        }
    };
}

/// `mending`, plus every skill Egregore's prompts tell an agent to follow and every skill those name in turn, each
/// given only to the roles whose prompts reach it.
const BASELINE_SKILLS: &[BaselineSkill] = &[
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
        roles: EVERY_ROLE,
    },
    BaselineSkill { name: "implementation-flow", files: &[skill_md!("implementation-flow")], roles: IMPLEMENTATION },
    BaselineSkill { name: "commit-standards", files: &[skill_md!("commit-standards")], roles: IMPLEMENTATION },
    BaselineSkill { name: "pr-authoring", files: &[skill_md!("pr-authoring")], roles: IMPLEMENTATION },
    BaselineSkill { name: "issue-authoring", files: &[skill_md!("issue-authoring")], roles: EVERY_ROLE },
    BaselineSkill { name: "branch-standards", files: &[skill_md!("branch-standards")], roles: IMPLEMENTATION },
    BaselineSkill { name: "humanize", files: &[skill_md!("humanize")], roles: IMPLEMENTATION },
    BaselineSkill { name: "humanize-technical", files: &[skill_md!("humanize-technical")], roles: IMPLEMENTATION },
];

/// Returns the baseline skills `role` receives.
pub(super) fn baseline_skills(role: Role) -> impl Iterator<Item = &'static BaselineSkill> {
    BASELINE_SKILLS.iter().filter(move |skill| skill.roles.contains(&role))
}

const HERDR_INSTRUCTIONS: &str = include_str!("prompts/herdr_instructions.md");

/// Returns the Herdr instructions, with sub-agent examples that start `program`.
pub(super) fn herdr_instructions(program: &str) -> String {
    HERDR_INSTRUCTIONS.replace("{{program}}", program)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    use egregore_domain::daemon::roles::Role;

    use super::{baseline_skills, herdr_instructions};

    /// The texts each role's agent reads, relative to the repository root. A text sent to more than one role is listed
    /// under each.
    const ROLE_PROMPTS: &[(Role, &[&str])] = &[
        (
            Role::Spec,
            &[
                "crates/engine/src/prompts/daemon_spec_prompt.md",
                "crates/engine/src/prompts/spec_landing_issue.md",
                "crates/engine/src/prompts/spec_landing_file.md",
                "crates/engine/src/prompts/spec_landing_both.md",
                "crates/engine/src/prompts/reporting_section.md",
                "crates/engine/src/prompts/demiurge_report_instruction.md",
                "crates/engine/src/prompts/decision_answer_message.md",
                "crates/domain/src/daemon/stall/prompts/nudge.md",
                "crates/domain/src/daemon/stall/prompts/nudge_no_spec.md",
                "crates/domain/src/daemon/stall/prompts/nudge_same_status.md",
                "crates/harnesses/src/environment/prompts/herdr_instructions.md",
            ],
        ),
        (
            Role::Implementation,
            &[
                "crates/engine/src/prompts/daemon_kickoff_prompt.md",
                "crates/engine/src/prompts/kickoff_spec_section.md",
                "crates/engine/src/prompts/kickoff_review_passes_section.md",
                "crates/engine/src/prompts/decisions_prompt.md",
                "crates/engine/src/prompts/reporting_section.md",
                "crates/engine/src/prompts/demiurge_report_instruction.md",
                "crates/engine/src/prompts/ci_repair_prompt.md",
                "crates/engine/src/prompts/comment_handover_prompt.md",
                "crates/engine/src/prompts/conflict_repair_prompt.md",
                "crates/engine/src/prompts/decision_answer_message.md",
                "crates/engine/src/daemon/prompts/verdict_message.md",
                "crates/engine/src/daemon/prompts/verdict_triage_run.md",
                "crates/domain/src/daemon/prompts/branch_update_message.md",
                "crates/domain/src/daemon/prompts/ci_repair_failed_run.md",
                "crates/domain/src/daemon/prompts/ci_repair_message.md",
                "crates/domain/src/daemon/prompts/comment_message.md",
                "crates/domain/src/daemon/prompts/conflict_message.md",
                "crates/domain/src/daemon/prompts/stack_closed_message.md",
                "crates/domain/src/daemon/prompts/stack_merged_message.md",
                "crates/domain/src/daemon/stall/prompts/nudge.md",
                "crates/domain/src/daemon/stall/prompts/nudge_no_pull_request.md",
                "crates/domain/src/daemon/stall/prompts/nudge_red_ci.md",
                "crates/domain/src/daemon/stall/prompts/nudge_same_status.md",
                "crates/harnesses/src/environment/prompts/herdr_instructions.md",
            ],
        ),
        (
            Role::Demiurge,
            &[
                "crates/engine/src/prompts/demiurge_prompt.md",
                "crates/engine/src/prompts/demiurge_watch_prompt.md",
                "crates/engine/src/prompts/decision_channel_answer_note.md",
                "crates/engine/src/prompts/decision_raised_note.md",
                "crates/domain/src/daemon/prompts/spec_review_request_message.md",
                "crates/harnesses/src/prompts/demiurge_wait_instruction.md",
                "crates/harnesses/src/environment/prompts/herdr_instructions.md",
            ],
        ),
    ];

    /// Markdown under `crates/` that no launched agent reads: the classifier's prompt and the snag issue body.
    const NOT_AGENT_PROMPTS: &[&str] =
        &["crates/classify/src/prompts/classify_prompt.md", "crates/engine/src/snag_issue_template.md"];

    fn repo_root() -> &'static Path {
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
    }

    fn backticked_words(text: &str) -> impl Iterator<Item = &str> {
        text.split('`').skip(1).step_by(2)
    }

    fn collect_markdown_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                collect_markdown_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                out.push(path);
            }
        }
    }

    fn read(relative: &str) -> String {
        fs::read_to_string(repo_root().join(relative)).expect("prompt")
    }

    fn repo_skills() -> BTreeSet<String> {
        fs::read_dir(repo_root().join("skills"))
            .expect("skills dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// Returns the skills in `skills/` that `texts` name, closed over the skills those name in turn, plus `mending`.
    fn skills_reached(texts: &[String], repo_skills: &BTreeSet<String>) -> BTreeSet<String> {
        let named = |text: &str| -> Vec<String> {
            backticked_words(text).filter(|word| repo_skills.contains(*word)).map(str::to_owned).collect()
        };
        let mut reached: BTreeSet<String> = BTreeSet::from(["mending".to_owned()]);
        let mut pending: Vec<String> =
            texts.iter().flat_map(|text| named(text)).chain(["mending".to_owned()]).collect();
        while let Some(skill) = pending.pop() {
            let text = read(&format!("skills/{skill}/SKILL.md"));
            for next in named(&text) {
                if reached.insert(next.clone()) {
                    pending.push(next);
                }
            }
            reached.insert(skill);
        }
        reached
    }

    #[test]
    fn each_role_gets_exactly_the_skills_its_prompts_name_in_turn_and_mending() {
        // Setup
        let repo_skills = repo_skills();

        for (role, prompts) in ROLE_PROMPTS {
            let texts: Vec<String> = prompts.iter().map(|prompt| read(prompt)).collect();

            // Execute
            let expected = skills_reached(&texts, &repo_skills);
            let given: BTreeSet<String> = baseline_skills(*role).map(|skill| skill.name.to_owned()).collect();

            // Assert
            assert_eq!(given, expected, "the {} role", role.as_str());
        }
    }

    #[test]
    fn every_prompt_file_belongs_to_a_role() {
        // Setup
        let mut files = Vec::new();
        for crate_dir in fs::read_dir(repo_root().join("crates")).expect("crates dir") {
            let src = crate_dir.expect("entry").path().join("src");
            if src.is_dir() {
                collect_markdown_files(&src, &mut files);
            }
        }
        let listed: BTreeSet<&str> = ROLE_PROMPTS
            .iter()
            .flat_map(|(_, prompts)| prompts.iter().copied())
            .chain(NOT_AGENT_PROMPTS.iter().copied())
            .collect();

        // Execute
        let unlisted: Vec<String> = files
            .iter()
            .map(|path| path.strip_prefix(repo_root()).expect("under the repository").display().to_string())
            .filter(|relative| !listed.contains(relative.as_str()))
            .collect();

        // Assert
        assert!(unlisted.is_empty(), "prompts no role lists: {unlisted:?}");
        assert!(files.len() > NOT_AGENT_PROMPTS.len(), "the walk found the prompts");
    }

    #[test]
    fn the_herdr_instructions_address_the_agents_own_terminal_and_start_the_harness() {
        // Setup
        let program = "agy -i";

        // Execute
        let text = herdr_instructions(program);

        // Assert
        assert!(text.contains("hc send $HC_TERMINAL_ID"), "{text}");
        assert!(text.contains("agy -i \""), "{text}");
        assert!(!text.contains("{{"), "{text}");
    }
}
