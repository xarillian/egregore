//! Every prompt Egregore sends to a model, with who reads it and when.

use crate::roles::Role;

const EVERY_ROLE: &[Role] = &Role::ALL;
const SERVITORS: &[Role] = &[Role::Spec, Role::Implementation];
const SPEC: &[Role] = &[Role::Spec];
const IMPLEMENTATION: &[Role] = &[Role::Implementation];
const AEON: &[Role] = &[Role::Aeon];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    /// The agents Egregore launches in these roles.
    Roles(&'static [Role]),
    /// Every session whose harness config registers this hook, whether or not Egregore launched it.
    SessionsWithHook(&'static str),
    /// The model that judges classifiers and lints.
    DecisionModel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prompt {
    /// The file, relative to the repository root.
    pub source: &'static str,
    /// The template as written, with its `{{placeholders}}` unfilled.
    pub text: &'static str,
    pub reader: Reader,
    /// The moment the prompt is sent, or the prompt it is part of.
    pub when: &'static str,
    pub purpose: &'static str,
}

impl Prompt {
    /// Returns the prompt's name: its file name without `.md`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        let file = self.source.rsplit('/').next().unwrap_or(self.source);
        file.strip_suffix(".md").unwrap_or(file)
    }

    /// Returns the prompt called `name`, in any letter case.
    #[must_use]
    pub fn named(name: &str) -> Option<&'static Self> {
        PROMPTS.iter().find(|prompt| prompt.name().eq_ignore_ascii_case(name))
    }

    #[must_use]
    pub fn is_read_by(&self, role: &Role) -> bool {
        matches!(self.reader, Reader::Roles(roles) if roles.contains(role))
    }
}

macro_rules! prompt {
    ($source:literal, $reader:expr, $when:literal, $purpose:literal) => {
        Prompt {
            source: $source,
            text: include_str!(concat!("../../../", $source)),
            reader: $reader,
            when: $when,
            purpose: $purpose,
        }
    };
}

pub const PROMPTS: &[Prompt] = &[
    prompt!(
        "crates/factory/workflows/src/prompts/daemon_kickoff_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "The daemon launches an implementing agent for an issue",
        "Checks that the issue is still open work, then gives the steps from code to pull request"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/kickoff_spec_section.md",
        Reader::Roles(IMPLEMENTATION),
        "In the kickoff prompt, when the issue has a spec",
        "Hands over the spec as the pathway, and asks for the additions it names"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/kickoff_review_passes_section.md",
        Reader::Roles(IMPLEMENTATION),
        "In the kickoff prompt, when self-review is on and the harness has steps",
        "Lists the self-review steps to do before opening the pull request"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/decisions_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "In the kickoff and CI repair prompts",
        "Says which decisions to ask about, which to document, and which to make alone"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/daemon_spec_prompt.md",
        Reader::Roles(SPEC),
        "The daemon launches a spec agent for an issue",
        "Asks for a spec, submitted or sent back as blocked"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/denied_spec_section.md",
        Reader::Roles(SPEC),
        "In the spec prompt, when the spec was denied and its writer is gone",
        "Hands over the denied spec, who denied it, and why"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/spec_landing.md",
        Reader::Roles(SPEC),
        "In the spec prompt",
        "Says where a submitted spec is stored"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/ci_repair_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "CI failed or review triage sent the change back, and no agent is on the branch, so the daemon launches one",
        "Asks for a fix pushed to the pull request, with the failed job logs, the failed lints, or the rules"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/ci_repair_workflow_failure.md",
        Reader::Roles(IMPLEMENTATION),
        "In the CI repair prompt, when a workflow failed",
        "Points the agent at the failed job logs"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/ci_repair_lint_failure.md",
        Reader::Roles(IMPLEMENTATION),
        "In the CI repair prompt, when the decision-model lints failed",
        "Points the agent at the failed lints"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/ci_repair_sent_back.md",
        Reader::Roles(IMPLEMENTATION),
        "In the CI repair prompt, when review triage sent the change back",
        "Names the rules that sent it back"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/conflict_repair_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "A pull request conflicts and no agent is on the branch, so the daemon launches one",
        "Asks for a merge of the default branch with the conflicts resolved"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/comment_handover_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "Comments arrive and no agent is on the branch, so the daemon launches one",
        "Hands over the comments to address"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/pull_request_markers.md",
        Reader::Roles(IMPLEMENTATION),
        "In the kickoff, CI repair, conflict repair, and comment handover prompts",
        "Says which markers in the pull request body the agent keeps"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/ci_repair_message.md",
        Reader::Roles(IMPLEMENTATION),
        "CI fails on a running agent's pull request",
        "Asks the agent to fix the failure and push"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/ci_repair_failed_run.md",
        Reader::Roles(IMPLEMENTATION),
        "In the CI repair message, when the failed run has a URL",
        "Links the failed run"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/lint_repair_message.md",
        Reader::Roles(IMPLEMENTATION),
        "Decision-model lints fail on a running agent's pull request",
        "Hands over each failed lint and asks for a fix and a push"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/sent_back_message.md",
        Reader::Roles(IMPLEMENTATION),
        "Review triage sends a running agent's pull request back",
        "Names the rules that sent it back and asks for a fix and a push"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/conflict_message.md",
        Reader::Roles(IMPLEMENTATION),
        "A running agent's pull request conflicts with the default branch",
        "Asks the agent to merge, resolve, verify, and push"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/comment_message.md",
        Reader::Roles(IMPLEMENTATION),
        "Comments arrive on a running agent's work",
        "Hands over the comments to address"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/verdict_message.md",
        Reader::Roles(IMPLEMENTATION),
        "Review triage changes its verdict on a running agent's pull request",
        "Reports the verdict and says which holds need no code change"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/verdict_triage_run.md",
        Reader::Roles(IMPLEMENTATION),
        "In the verdict message, when the verdict has a triage run",
        "Links the triage run"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/branch_update_message.md",
        Reader::Roles(IMPLEMENTATION),
        "The merge queue updates a running agent's branch",
        "Tells the agent to pull before it pushes again"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/stack_merged_message.md",
        Reader::Roles(IMPLEMENTATION),
        "The pull request under a stacked one merges",
        "Names the new base and releases held work"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/stack_closed_message.md",
        Reader::Roles(IMPLEMENTATION),
        "The pull request under a stacked one closes unmerged",
        "Tells the agent that its base is gone"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/spec_denied_message.md",
        Reader::Roles(SPEC),
        "A spec is denied while its spec agent still runs",
        "Gives the reason and asks for a new revision"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/stop_request_message.md",
        Reader::Roles(SERVITORS),
        "The operator presses Stop while the agent works",
        "Asks the agent to finish its step and end its turn"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/continue_message.md",
        Reader::Roles(SERVITORS),
        "The daemon polls again, or the operator resumes an agent that was asked to stop",
        "Tells the agent to pick up where it stopped"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge.md",
        Reader::Roles(SERVITORS),
        "The stall watch finds an agent that stopped making progress",
        "Says what looks stalled, the next step, and when the session is stopped"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge_no_spec.md",
        Reader::Roles(SPEC),
        "In the nudge, when a spec agent submitted no spec",
        "Gives the commands that submit a spec or block the issue"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge_no_pull_request.md",
        Reader::Roles(IMPLEMENTATION),
        "In the nudge, when an implementing agent opened no pull request",
        "Asks for the pull request"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge_red_ci.md",
        Reader::Roles(IMPLEMENTATION),
        "In the nudge, when CI stays red",
        "Asks for a fix to the CI failure"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge_same_status.md",
        Reader::Roles(SERVITORS),
        "In the nudge, when an agent shows the same status for too long",
        "Suggests a change of approach unless the step really runs that long"
    ),
    prompt!(
        "crates/swarm/daemon/src/prompts/aeon_base.md",
        Reader::Roles(AEON),
        "The aeon launches",
        "Sets the aeon's orchestrator voice, truesight, board discipline, and swarm supervision"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/aeon_factory.md",
        Reader::Roles(AEON),
        "In the aeon's standing prompt when the factory controller is enabled",
        "Sets the aeon's factory duties, spec and pull request gates, issue shaping, and guardrails"
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/aeon_watch_prompt.md",
        Reader::Roles(AEON),
        "The daemon asks the aeon for a watch pass",
        "Points the aeon at what changed since its last watch"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/spec_review_request_message.md",
        Reader::Roles(AEON),
        "A spec agent submits a spec for review",
        "Asks the aeon to approve the spec or send it back"
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/question_message.md",
        Reader::Roles(AEON),
        "A servitor asks the aeon a question",
        "Asks the aeon to answer it or to put it before the operator"
    ),
    prompt!(
        "crates/swarm/runtime/src/prompts/agent_limits.md",
        Reader::Roles(EVERY_ROLE),
        "At launch, on a machine that limits agents",
        "States the CPU and memory limits that every agent shares"
    ),
    prompt!(
        "crates/swarm/runtime/src/prompts/archon_limits.md",
        Reader::Roles(EVERY_ROLE),
        "At the launch of an archon, and of no other agent",
        "States the archon's own shares, budget, and context limit"
    ),
    prompt!(
        "crates/swarm/runtime/src/prompts/memory_stop.md",
        Reader::Roles(EVERY_ROLE),
        "The system stops a process in an agent's scope because memory ran out",
        "Says that memory was the reason and that the code may be correct"
    ),
    prompt!(
        "crates/harness/env/src/environment/prompts/herdr_instructions.md",
        Reader::Roles(EVERY_ROLE),
        "At launch, unless one of the operator's hooks already gives them, and when the `herdr` hook runs in a Herdr terminal",
        "Explains how to start, wait for, and clean up subagents with `hc`"
    ),
    prompt!(
        "crates/harness/env/src/environment/prompts/mending_nudge.md",
        Reader::SessionsWithHook("mending"),
        "A tool call fails",
        "Asks whether the failure is a snag, and to record it when it is"
    ),
    prompt!(
        "oneironautics/src/prompts/MEMORY_INSTRUCTIONS.md",
        Reader::SessionsWithHook("oneironautics context"),
        "The `oneironautics context` hook runs at session start",
        "Explains how to search the memory log"
    ),
    prompt!(
        "crates/factory/classify/src/prompts/classify_prompt.md",
        Reader::DecisionModel,
        "Triage or a lint judges a rubric with `backend = \"harness\"`",
        "Asks for one answer to each rubric question and treats the judged data as untrusted"
    ),
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{PROMPTS, Prompt};
    use crate::roles::Role;
    use crate::templates::{PULL_REQUEST, SNAG};

    fn repo_root() -> &'static Path {
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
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

    #[test]
    fn every_prompt_file_is_listed() {
        // Setup
        let mut files = Vec::new();
        for tier in ["factory", "harness", "swarm"] {
            for crate_dir in fs::read_dir(repo_root().join("crates").join(tier)).expect("tier dir") {
                let src = crate_dir.expect("entry").path().join("src");
                if src.is_dir() {
                    collect_markdown_files(&src, &mut files);
                }
            }
        }
        collect_markdown_files(&repo_root().join("oneironautics/src"), &mut files);
        let listed: BTreeSet<&str> = PROMPTS.iter().map(|prompt| prompt.source).collect();

        // Execute
        let found: BTreeSet<String> = files
            .iter()
            .map(|path| path.strip_prefix(repo_root()).expect("under the repository").display().to_string())
            .collect();

        // Assert
        assert_eq!(found.iter().map(String::as_str).collect::<BTreeSet<_>>(), listed);
    }

    #[test]
    fn no_prompt_skill_or_command_names_a_heading_that_a_template_can_change() {
        // Setup
        let mut files = Vec::new();
        for dir in ["skills", "commands"] {
            collect_markdown_files(&repo_root().join(dir), &mut files);
        }
        let mut texts: Vec<(String, String)> =
            PROMPTS.iter().map(|prompt| (prompt.source.to_owned(), prompt.text.to_owned())).collect();
        texts.extend(files.iter().map(|path| (path.display().to_string(), fs::read_to_string(path).expect("text"))));
        let headings: Vec<&str> = [PULL_REQUEST, SNAG]
            .iter()
            .flat_map(|template| template.shipped().lines().map(str::trim))
            .filter(|line| line.starts_with('#'))
            .collect();

        // Execute
        let named: Vec<(&str, &str)> = texts
            .iter()
            .flat_map(|(source, text)| headings.iter().map(move |heading| (source.as_str(), text, *heading)))
            .filter(|(_, text, heading)| {
                let around: Vec<&str> = text.split(heading).collect();
                around.windows(2).any(|sides| !sides[0].ends_with('#') && !sides[1].starts_with(char::is_alphanumeric))
            })
            .map(|(source, _, heading)| (source, heading))
            .collect();

        // Assert
        assert!(!headings.is_empty());
        assert_eq!(named, []);
    }

    #[test]
    fn a_prompt_is_found_by_its_file_name_in_any_letter_case() {
        // Execute
        let found = ["nudge", "memory_instructions", "absent"].map(Prompt::named);

        // Assert
        assert_eq!(
            found.map(|prompt| prompt.map(|prompt| prompt.source)),
            [
                Some("crates/factory/rules/src/daemon/stall/prompts/nudge.md"),
                Some("oneironautics/src/prompts/MEMORY_INSTRUCTIONS.md"),
                None
            ]
        );
    }

    #[test]
    fn no_two_prompts_share_a_name() {
        // Execute
        let names: BTreeSet<String> = PROMPTS.iter().map(|prompt| prompt.name().to_ascii_lowercase()).collect();

        // Assert
        assert_eq!(names.len(), PROMPTS.len());
    }

    #[test]
    fn a_prompt_is_read_only_by_the_roles_it_names() {
        // Setup
        let nudge = Prompt::named("nudge").expect("nudge");
        let memory = Prompt::named("MEMORY_INSTRUCTIONS").expect("memory instructions");

        // Execute
        let readers = [nudge, memory].map(|prompt| Role::ALL.map(|role| prompt.is_read_by(&role)));

        // Assert
        assert_eq!(readers, [[true, true, false], [false, false, false]]);
    }
}
