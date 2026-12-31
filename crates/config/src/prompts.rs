//! Every prompt Egregore sends to a model, with who reads it and when.

use crate::roles::Role;

const EVERY_ROLE: &[Role] = &Role::ALL;
const SERVITORS: &[Role] = &[Role::Spec, Role::Implementation];
const ISSUE_AGENTS: &[Role] = &[Role::Spec, Role::Implementation, Role::Reviewer];
const SPEC: &[Role] = &[Role::Spec];
const IMPLEMENTATION: &[Role] = &[Role::Implementation];
const REVIEWER: &[Role] = &[Role::Reviewer];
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
    /// The name of the prompt that holds this one, or of the first when several do.
    pub part_of: Option<&'static str>,
    /// What the prompt says and when egregore sends it, for the operator.
    pub about: &'static str,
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
    ($source:literal, $reader:expr, $when:literal, $purpose:literal, $part_of:expr, $about:literal) => {
        Prompt {
            source: $source,
            text: include_str!(concat!("../../../", $source)),
            reader: $reader,
            when: $when,
            purpose: $purpose,
            part_of: $part_of,
            about: $about,
        }
    };
}

pub const PROMPTS: &[Prompt] = &[
    prompt!(
        "crates/factory/workflows/src/prompts/daemon_kickoff_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "The daemon launches an implementing agent for an issue",
        "Checks that the issue is still open work, then gives the steps from code to pull request",
        None,
        "Starts an implementing agent on an issue. The agent first checks each acceptance criterion against the \
         default branch. If the default branch already meets all of them, it closes the issue with the evidence. If \
         not, it writes the code, runs the project's checks, and opens one pull request."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/kickoff_spec_section.md",
        Reader::Roles(IMPLEMENTATION),
        "In the kickoff prompt, when the issue has a spec",
        "Hands over the spec as the pathway, and asks for the additions it names",
        Some("daemon_kickoff_prompt"),
        "The part of daemon_kickoff_prompt that holds the approved spec. egregore leaves it out if the issue has no \
         spec. The agent follows the spec's steps, but the issue's acceptance criteria decide when the work is done."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/kickoff_review_passes_section.md",
        Reader::Roles(IMPLEMENTATION),
        "In the kickoff prompt, when self-review is on and the harness has steps",
        "Lists the self-review steps to do before opening the pull request",
        Some("daemon_kickoff_prompt"),
        "The part of daemon_kickoff_prompt that lists the project's review passes, such as /simplify and \
         /code-review. egregore leaves it out if the project lists none. The agent runs each pass on its branch and \
         fixes what it finds before it opens the pull request."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/kickoff_adversarial_review_section.md",
        Reader::Roles(IMPLEMENTATION),
        "In the kickoff prompt, when the adversarial review is on",
        "Says how to request a review and answer its findings before opening the pull request",
        Some("daemon_kickoff_prompt"),
        "The part of daemon_kickoff_prompt that explains the adversarial review. The agent requests a review of its \
         commit, ends its turn until the report arrives, and decides which findings to act on. egregore leaves it out \
         if the project has the step off."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/kickoff_reviews_so_far_section.md",
        Reader::Roles(IMPLEMENTATION),
        "In the kickoff prompt, when the agent takes over a change that has reviews",
        "Hands over the findings with their answers, and says what the reviews wait for",
        Some("daemon_kickoff_prompt"),
        "The part of daemon_kickoff_prompt that holds the findings of the adversarial review. egregore adds it if the \
         agent that asked for the review is gone, so that the new agent answers the findings that have no answer yet."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/reviewer_prompt.md",
        Reader::Roles(REVIEWER),
        "The daemon launches a reviewer for a change",
        "Asks for the defects of the change and the criteria it does not meet",
        None,
        "Starts a reviewer on a change, before its pull request opens. The reviewer reads the issue, the approved spec, \
         and the commits, follows the steps from the settings, and submits a report. The report can be empty."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/reviewer_spec_section.md",
        Reader::Roles(REVIEWER),
        "In the reviewer's prompt, when the issue has a spec",
        "Holds the spec that the author worked from",
        Some("reviewer_prompt"),
        "The part of reviewer_prompt that holds the approved spec. egregore leaves it out if the issue has no spec."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/decisions_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "In the kickoff and CI repair prompts",
        "Says which decisions to ask about, which to document, and which to make alone",
        Some("daemon_kickoff_prompt"),
        "The part of daemon_kickoff_prompt and ci_repair_prompt that says who makes each decision. The agent asks the \
         aeon before it changes an acceptance criterion. It lists behavior that the issue did not ask for under \
         Divergences in the pull request. It chooses names, file layout, and tests itself."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/daemon_spec_prompt.md",
        Reader::Roles(SPEC),
        "The daemon launches a spec agent for an issue",
        "Asks for a spec, submitted or sent back as blocked",
        None,
        "Starts a spec agent on an issue. The agent reads the issue and the code, then submits a spec with the files \
         to change, the steps in order, the tests, and the risks. If the issue needs a decision from you first, the \
         agent sends it back with the reason."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/denied_spec_section.md",
        Reader::Roles(SPEC),
        "In the spec prompt, when the spec was denied and its writer is gone",
        "Hands over the denied spec, who denied it, and why",
        Some("daemon_spec_prompt"),
        "The part of daemon_spec_prompt that holds a denied spec, who denied it, and why. egregore adds it if the \
         agent that wrote the spec is gone, so that the new agent revises that spec instead of starting over."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/spec_landing.md",
        Reader::Roles(SPEC),
        "In the spec prompt",
        "Says where a submitted spec is stored",
        Some("daemon_spec_prompt"),
        "The sentence in daemon_spec_prompt that says where a submitted spec goes. egregore stores it in egregore.db \
         and does not change the issue's description."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/ci_repair_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "CI failed or review triage sent the change back, and no agent is on the branch, so the daemon launches one",
        "Asks for a fix pushed to the pull request, with the failed job logs, the failed lints, or the rules",
        None,
        "Starts an implementing agent on a pull request that fails CI or that review triage sent back, if no agent is \
         on its branch. Holds the end of each failed job's log, or the rules that sent the change back. The agent fixes \
         the cause and pushes to the same pull request."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/ci_repair_workflow_failure.md",
        Reader::Roles(IMPLEMENTATION),
        "In the CI repair prompt, when a workflow failed",
        "Points the agent at the failed job logs",
        Some("ci_repair_prompt"),
        "The part of ci_repair_prompt that names the CI workflow that failed, links the run, and holds the end of \
         each failed job's log."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/ci_repair_lint_failure.md",
        Reader::Roles(IMPLEMENTATION),
        "In the CI repair prompt, when the decision-model lints failed",
        "Points the agent at the failed lints",
        Some("ci_repair_prompt"),
        "The part of ci_repair_prompt that holds what the failed lints found. egregore uses it instead of \
         ci_repair_workflow_failure if a lint failed and no other check did."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/ci_repair_sent_back.md",
        Reader::Roles(IMPLEMENTATION),
        "In the CI repair prompt, when review triage sent the change back",
        "Names the rules that sent it back",
        Some("ci_repair_prompt"),
        "The part of ci_repair_prompt that names the rules that sent the change back. egregore uses it instead of \
         ci_repair_workflow_failure if review triage sent the change back and no check failed."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/ci_repair_operator_sent_back.md",
        Reader::Roles(IMPLEMENTATION),
        "In the CI repair prompt, when the operator sent the change back",
        "Asks the agent to read the reviews and comments on it",
        Some("ci_repair_prompt"),
        "The part of ci_repair_prompt that says that you sent the pull request back in the window, and what review \
         triage said about it. egregore uses it instead of ci_repair_workflow_failure if you sent the change back and \
         no check failed."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/conflict_repair_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "A pull request conflicts and no agent is on the branch, so the daemon launches one",
        "Asks for a merge of the default branch with the conflicts resolved",
        None,
        "Starts an implementing agent on a pull request that conflicts with the default branch, if no agent is on its \
         branch. The agent merges the default branch, resolves the conflicts, runs the project's checks, and pushes."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/comment_handover_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "Comments arrive and no agent is on the branch, so the daemon launches one",
        "Hands over the comments to address",
        None,
        "Starts an implementing agent on an issue or pull request that has new comments, if no agent is on its \
         branch. Holds the comments, oldest first. The agent addresses each one and pushes its changes."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/pull_request_markers.md",
        Reader::Roles(IMPLEMENTATION),
        "In the kickoff, CI repair, conflict repair, and comment handover prompts",
        "Says which markers in the pull request body the agent keeps",
        Some("daemon_kickoff_prompt"),
        "The part of the prompts that start an implementing agent that names the hidden markers in a pull request's \
         description. The agent keeps them when it edits the description, so that egregore still knows whose pull \
         request it is."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/ci_repair_message.md",
        Reader::Roles(IMPLEMENTATION),
        "CI fails on a running agent's pull request",
        "Asks the agent to fix the failure and push",
        None,
        "Tells the implementing agent on a branch that CI failed on its pull request. Names the failed workflow and \
         the commit. The agent fixes the cause and pushes."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/ci_repair_failed_run.md",
        Reader::Roles(IMPLEMENTATION),
        "In the CI repair message, when the failed run has a URL",
        "Links the failed run",
        Some("ci_repair_message"),
        "The part of ci_repair_message that links the failed CI run. egregore leaves it out if the run has no URL."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/lint_repair_message.md",
        Reader::Roles(IMPLEMENTATION),
        "Decision-model lints fail on a running agent's pull request",
        "Hands over each failed lint and asks for a fix and a push",
        None,
        "Tells the implementing agent on a branch that lints failed on its pull request. Holds what each failed lint \
         found. The agent fixes the code and pushes."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/sent_back_message.md",
        Reader::Roles(IMPLEMENTATION),
        "Review triage sends a running agent's pull request back",
        "Names the rules that sent it back and asks for a fix and a push",
        None,
        "Tells the implementing agent on a branch that review triage sent its change back. Names each rule that did, \
         with the answer that the judge leaned to. The agent fixes the code and pushes."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/operator_sent_back_message.md",
        Reader::Roles(IMPLEMENTATION),
        "You send a running agent's pull request back in the window",
        "Asks the agent to read the reviews and comments on it, and to push a fix",
        None,
        "Tells the implementing agent on a branch that you sent its pull request back in the window, and what review \
         triage said about it. The agent reads the reviews and comments, changes what they ask for, and pushes."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/conflict_message.md",
        Reader::Roles(IMPLEMENTATION),
        "A running agent's pull request conflicts with the default branch",
        "Asks the agent to merge, resolve, verify, and push",
        None,
        "Tells the implementing agent on a branch that its pull request conflicts with the default branch. The agent \
         merges the default branch, resolves the conflicts, runs the project's checks, and pushes."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/comment_message.md",
        Reader::Roles(IMPLEMENTATION),
        "Comments arrive on a running agent's work",
        "Hands over the comments to address",
        None,
        "Gives the implementing agent on a branch the new comments on its issue or pull request, oldest first. The \
         agent addresses each one."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/verdict_message.md",
        Reader::Roles(IMPLEMENTATION),
        "Review triage changes its verdict on a running agent's pull request",
        "Reports the verdict and says which holds need no code change",
        None,
        "Tells the implementing agent on a branch that review triage changed its verdict on the pull request. If a \
         classifier or the size limit held the pull request, the agent waits for your review. If the verdict names a \
         failed lint or rule, the agent fixes the code."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/verdict_triage_run.md",
        Reader::Roles(IMPLEMENTATION),
        "In the verdict message, when the verdict has a triage run",
        "Links the triage run",
        Some("verdict_message"),
        "The part of verdict_message that links the review triage run. egregore leaves it out if the verdict has no \
         URL."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/branch_update_message.md",
        Reader::Roles(IMPLEMENTATION),
        "The merge queue updates a running agent's branch",
        "Tells the agent to pull before it pushes again",
        None,
        "Tells the implementing agent on a branch that egregore updated the branch from the default branch. Names the \
         old and new commits, and the git pull command to run before the next push."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/stack_merged_message.md",
        Reader::Roles(IMPLEMENTATION),
        "The pull request under a stacked one merges",
        "Names the new base and releases held work",
        None,
        "Tells an implementing agent that the pull request its own one builds on has merged. Names the branch that \
         its pull request now targets. The agent can continue work that it held for the merge."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/stack_closed_message.md",
        Reader::Roles(IMPLEMENTATION),
        "The pull request under a stacked one closes unmerged",
        "Tells the agent that its base is gone",
        None,
        "Tells an implementing agent that the pull request its own one builds on has closed without merging. Names \
         the branch that its pull request still targets."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/spec_denied_message.md",
        Reader::Roles(SPEC),
        "A spec is denied while its spec agent still runs",
        "Gives the reason and asks for a new revision",
        None,
        "Tells the spec agent that wrote a spec that you or the aeon denied it, and why. The agent revises the spec \
         and submits it again."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/review_report_message.md",
        Reader::Roles(IMPLEMENTATION),
        "A review of the agent's change has findings",
        "Gives the findings, and asks for an answer to each one",
        None,
        "Tells the implementing agent what the adversarial review of its change found. The agent decides which findings \
         it acts on, and records a reason for each one that it declines. The findings are advice and block nothing."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/review_over_message.md",
        Reader::Roles(IMPLEMENTATION),
        "A review of the agent's change ends without findings",
        "Says how the review ended, and asks for the pull request or the next review",
        None,
        "Tells the implementing agent that the adversarial review of its change found nothing, that you skipped it, or \
         that the settings no longer ask for it. The agent then opens its pull request."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/stop_request_message.md",
        Reader::Roles(ISSUE_AGENTS),
        "The operator presses Stop while the agent works",
        "Asks the agent to finish its step and end its turn",
        None,
        "Tells an agent that you pressed Stop. The agent finishes the step that it is on, starts nothing new, and \
         ends its turn."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/continue_message.md",
        Reader::Roles(ISSUE_AGENTS),
        "The daemon polls again, or the operator resumes an agent that was asked to stop",
        "Tells the agent to pick up where it stopped",
        None,
        "Tells an agent that you stopped to continue. The agent picks up where it stopped, or ends its turn if its \
         work was done."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge.md",
        Reader::Roles(ISSUE_AGENTS),
        "The stall watch finds an agent that stopped making progress",
        "Says what looks stalled, the next step, and when its terminal is closed",
        None,
        "Tells an agent that it looks stalled. An agent is stalled if it stopped before its step was done, or if its \
         status did not change, for 30 minutes. Nudge after, on Global's Harnesses page, sets that time for each \
         harness. Names the next step. If the agent stays stalled for the same time again, egregore closes its \
         terminal, and then resumes the session or asks you."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/resume.md",
        Reader::Roles(SERVITORS),
        "The daemon resumes the session of an agent that it stopped for a stall",
        "Says why the terminal was closed, the next step, and what the next stall does",
        None,
        "Continues the session of an agent that egregore stopped because it stalled. The agent keeps its worktree, its \
         branch, and what it knows. Says what egregore saw, and what happens if the session stalls again."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/stalled_repair_prompt.md",
        Reader::Roles(IMPLEMENTATION),
        "A repair agent stalled and its session does not go on, so the daemon launches a new one",
        "Asks for the state of the pull request to be read and what still stands to be fixed",
        None,
        "Starts a new agent on a pull request whose repair agent stalled. The agent reads the CI, conflicts, and open \
         threads of the pull request itself, because they can have changed since the first agent started."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/stalled_agent_section.md",
        Reader::Roles(SERVITORS),
        "In the first prompt of an agent that takes over from a stalled one",
        "Hands over each stall, the last message, and the operator's note",
        Some("daemon_kickoff_prompt"),
        "The part of daemon_kickoff_prompt, daemon_spec_prompt, or stalled_repair_prompt that tells a new agent about \
         the stalled agent before it. Holds when and why that agent stalled, its last message, and what you wrote when \
         you answered. The new agent starts from the commits and changes in the worktree."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge_no_spec.md",
        Reader::Roles(SPEC),
        "In the nudge, when a spec agent submitted no spec",
        "Gives the commands that submit a spec or block the issue",
        Some("nudge"),
        "The next step in nudge for a spec agent that stopped without submitting a spec. Gives the command that \
         submits the spec, and the command that sends the issue back."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge_no_report.md",
        Reader::Roles(REVIEWER),
        "In the nudge, when a reviewer submitted no report",
        "Gives the commands that submit a report or say that there are no findings",
        Some("nudge"),
        "The next step in nudge for a reviewer that stopped without a report. Gives the command that submits the \
         report, and the command for a review that found nothing."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge_no_pull_request.md",
        Reader::Roles(IMPLEMENTATION),
        "In the nudge, when an implementing agent opened no pull request",
        "Asks for the pull request",
        Some("nudge"),
        "The next step in nudge for an implementing agent that stopped without opening a pull request. Tells it to \
         finish the work and open one."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge_red_ci.md",
        Reader::Roles(IMPLEMENTATION),
        "In the nudge, when CI stays red",
        "Asks for a fix to the CI failure",
        Some("nudge"),
        "The next step in nudge for an agent that stopped while CI still fails on its pull request. Names the branch \
         and the failed commit, and tells the agent to push a fix."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/stall/prompts/nudge_same_status.md",
        Reader::Roles(ISSUE_AGENTS),
        "In the nudge, when an agent shows the same status for too long",
        "Suggests a change of approach unless the step really runs that long",
        Some("nudge"),
        "The next step in nudge for an agent that is working but has not changed its status or its command. Tells it \
         to change its approach if it is stuck, and to carry on if the step takes this long."
    ),
    prompt!(
        "crates/swarm/daemon/src/prompts/aeon_base.md",
        Reader::Roles(AEON),
        "The aeon launches",
        "Sets the aeon's orchestrator voice, truesight, board discipline, and swarm supervision",
        None,
        "The first half of the prompt that starts the aeon. Tells it to answer you before anything else, to read the \
         source before it states a fact, and to supervise the other agents."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/aeon_factory.md",
        Reader::Roles(AEON),
        "In the aeon's standing prompt when the factory controller is enabled",
        "Sets the aeon's factory duties, spec and pull request gates, issue shaping, and guardrails",
        Some("aeon_base"),
        "The second half of the prompt that starts the aeon, after aeon_base. Tells it how to answer agents' \
         questions, review specs, check that a pull request is ready, and write issues. Forbids it to approve or \
         merge pull requests."
    ),
    prompt!(
        "crates/factory/workflows/src/prompts/aeon_watch_prompt.md",
        Reader::Roles(AEON),
        "The daemon asks the aeon for a watch pass",
        "Points the aeon at what changed since its last watch",
        None,
        "Tells the aeon to check on the agents. egregore sends it every 15 minutes, unless aeon.watch_minutes says \
         otherwise. The aeon reads what changed since its last check, and the board."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/spec_review_request_message.md",
        Reader::Roles(AEON),
        "A spec agent submits a spec for review",
        "Asks the aeon to approve the spec or send it back",
        None,
        "Tells the aeon that a spec agent submitted a spec. The aeon compares the spec with the issue's acceptance \
         criteria, then approves, revises, or denies it, or posts it on the board for you. No implementing agent \
         starts before the spec is approved."
    ),
    prompt!(
        "crates/factory/rules/src/daemon/prompts/question_message.md",
        Reader::Roles(AEON),
        "A servitor asks the aeon a question",
        "Asks the aeon to answer it or to put it before the operator",
        None,
        "Gives the aeon a question from an agent, with the reason that the agent asks. The aeon answers it. If the \
         answer changes what users see or changes an acceptance criterion, the aeon posts the question on the board \
         for you."
    ),
    prompt!(
        "crates/swarm/runtime/src/prompts/agent_limits.md",
        Reader::Roles(EVERY_ROLE),
        "At launch, on a machine that limits agents",
        "States the CPU and memory limits that every agent shares",
        None,
        "Tells an agent how much CPU and memory all agents on this computer share, and what happens at each limit. \
         egregore leaves it out if the computer has no limits."
    ),
    prompt!(
        "crates/swarm/runtime/src/prompts/archon_limits.md",
        Reader::Roles(EVERY_ROLE),
        "At the launch of an archon, and of no other agent",
        "States the archon's own shares, budget, and context limit",
        None,
        "Tells an archon its own limits: its part of the CPU and memory, how often other agents can wake it, and when \
         it starts a new session."
    ),
    prompt!(
        "crates/swarm/runtime/src/prompts/archon_projects.md",
        Reader::Roles(EVERY_ROLE),
        "At the launch of an archon that `implement_in` lets change a project",
        "Tells the archon how to make a worktree, open a pull request, and finish it",
        None,
        "Tells an archon which projects it can change, and how: it makes a worktree with egregore worktree create, \
         opens the pull request with egregore pr open, and finishes it. egregore gives it only to an archon that has \
         projects in implement_in."
    ),
    prompt!(
        "crates/swarm/runtime/src/prompts/memory_stop.md",
        Reader::Roles(EVERY_ROLE),
        "The system stops a process in an agent's scope because memory ran out",
        "Says that memory was the reason and that the code may be correct",
        None,
        "Tells an agent that the computer ran out of memory and stopped some of its processes. The agent runs the \
         command again with fewer jobs before it changes any code."
    ),
    prompt!(
        "crates/harness/env/src/environment/prompts/herdr_instructions.md",
        Reader::Roles(EVERY_ROLE),
        "At launch, unless one of the operator's hooks already gives them, and when the `herdr` hook runs in a Herdr terminal",
        "Explains how to start, wait for, and clean up subagents with `hc`",
        None,
        "Explains the hc commands that start, list, read, and stop agents in Herdr. egregore gives it to each agent \
         at launch, unless one of your own hooks already does."
    ),
    prompt!(
        "crates/harness/env/src/environment/prompts/mending_nudge.md",
        Reader::SessionsWithHook("mending"),
        "A tool call fails",
        "Asks whether the failure is a snag, and to record it when it is",
        None,
        "Tells an agent that a tool call failed, and to check whether the failure is a snag before it retries. If it \
         is, the agent records it with egregore snag. Sent in every session that registers the mending hook, \
         including your own."
    ),
    prompt!(
        "oneironautics/src/prompts/MEMORY_INSTRUCTIONS.md",
        Reader::SessionsWithHook("oneironautics context"),
        "The `oneironautics context` hook runs at session start",
        "Explains how to search the memory log",
        None,
        "Explains how to search the log of every past agent session on this computer with oneironautics query. Sent \
         at the start of every session that registers the oneironautics context hook, including your own."
    ),
    prompt!(
        "crates/factory/classify/src/prompts/classify_prompt.md",
        Reader::DecisionModel,
        "Triage or a lint judges a rubric with `backend = \"harness\"`",
        "Asks for one answer to each rubric question and treats the judged data as untrusted",
        None,
        "Gives a model the questions from one triage rule or lint, and the issue or change to judge. The model \
         returns one answer to each question. egregore uses it if the project's judge is a harness instead of Jev."
    ),
];

/// What stands in place of each `{{placeholder}}` when egregore sends a prompt, for the operator.
pub const PLACEHOLDERS: &[(&str, &str)] = &[
    ("agent", "The label of the agent that asks, such as 42-ldthmrgp."),
    ("agent_marker", "The comment signature, and then a hidden tag that tells egregore which agent wrote the comment."),
    ("agent_wakes_per_day", "The number of times a day that other agents can wake the archon."),
    ("allowed_projects", "The projects that the archon can change, from its implement_in setting."),
    ("base", "The commit at which the change left the main branch."),
    ("branch", "The branch that the agent works on, such as egregore/issue-12."),
    ("by", "Who denied the spec."),
    ("commit", "The commit that the review covers."),
    ("comments", "The new comments, oldest first, as their authors wrote them."),
    ("context_limit", "The number of tokens at which the archon starts a new session."),
    ("cores", "The number of CPU cores that all agents on this computer share."),
    ("count", "The number of processes that stopped."),
    ("decisions", "The text of decisions_prompt."),
    ("default_branch", "The project's main branch, such as main."),
    ("default_tip", "The newest commit on the main branch."),
    (
        "description",
        "In an agent's first prompt, the text of the issue. In verdict_message, the reasons for the verdict.",
    ),
    ("earlier_agent", "The text of stalled_agent_section, which hands over from the stalled agent."),
    ("episode", "The number of the current claim. If an issue is reopened and claimed again, it gets a new number."),
    ("failed_job_logs", "The end of the log of each failed CI job. Empty if there are no logs."),
    ("failed_run", "The text of ci_repair_failed_run. Empty if the failed run has no URL."),
    (
        "failure",
        "The text of ci_repair_workflow_failure, ci_repair_lint_failure, ci_repair_sent_back, or \
         ci_repair_operator_sent_back.",
    ),
    (
        "findings",
        "What each failed lint found, what review triage said about the change, or each finding of the adversarial \
         review.",
    ),
    ("head_ref", "The branch of the pull request."),
    ("head_sha", "The newest commit on the pull request's branch."),
    ("id", "The ID of the question, such as q-3."),
    ("inspect", "What the agent looks at first: the logs of the failed run, or the code that a lint or a rule names."),
    ("issue", "The issue number without #, for use in a command."),
    ("issue_arg", "The issue number without #, for use in a command."),
    ("issue_id", "The issue, such as #12, or OPS-7 in Linear."),
    ("last_seen", "The agent's last status message and the command that it was running. Empty if neither is known."),
    ("machine_cores", "The number of CPU cores that this computer has."),
    ("memory_gib", "The memory that all agents on this computer share, in GiB."),
    ("merge_commit_sha", "The commit that merged the pull request underneath."),
    ("new_base", "The branch that the stacked pull request now targets."),
    ("new_head_sha", "The newest commit on the branch after the update."),
    ("next_stall", "What egregore does if the session stalls again: it resumes the session, or it asks you."),
    (
        "next_step",
        "The step that the agent should take now. In nudge, it is the text of one of the other nudge prompts. After a \
         review, it says whether another one follows. After self-review, it is how the change gets its pull request.",
    ),
    ("note", "What you wrote to the new agent when you answered. Empty if you wrote nothing."),
    ("old_head_sha", "The newest commit on the branch before the update."),
    ("number", "The number of the review within its change, starting at 1."),
    ("open_pull_requests", "The number of pull requests that the archon can have open at the same time."),
    ("outcome", "How the review ended: without findings, skipped by you, or dropped in the settings."),
    ("own_scope", "The archon's own part of the CPU and memory. Empty if it has none."),
    ("passes", "The steps of self-review, as a list."),
    ("pr_number", "The number of the pull request, without #."),
    ("program", "The command that starts the agent's harness, such as claude."),
    ("program_with_model", "The command that starts the agent's harness with a chosen model and effort."),
    ("project", "The folder of the project."),
    ("projects", "Every project in Global, with its repository and folder."),
    ("pull", "The git command that updates the agent's copy of the branch. It rebases on GitLab and merges elsewhere."),
    ("pull_request_markers", "The text of pull_request_markers."),
    ("question", "The question that the agent asks."),
    ("questions", "The question and the possible answers of each rule or lint."),
    ("reason", "Why the spec was denied, or a sentence that says that no reason was given."),
    ("recorded_base", "The branch that the stacked pull request still targets."),
    ("repo", "The repository, such as xarillian/egregore."),
    ("report", "When and why the earlier agent stalled, and its last message."),
    ("reviewer", "The harness and model that reviewed the change, such as antigravity/gemini-pro."),
    ("role", "The kind of agent: spec agent, implementing agent, or CI repair agent."),
    ("run_url", "The link to the failed CI run."),
    ("spec", "The full text of the spec."),
    ("spec_landing", "The text of spec_landing, which says where egregore stores the spec."),
    ("spec_ref", "The ID of the stored spec."),
    ("stall", "What egregore saw when the agent stalled, such as idle 31m with no open pull request."),
    ("steps", "The instructions for the reviewer from the settings, as a list."),
    ("state", "The result of review triage, such as success or failure."),
    ("state_json", "The issue or the change that the judge reads, as JSON."),
    ("target", "The pull request or issue that has the new comments."),
    ("target_url", "The link to the review triage run."),
    ("task", "What the agent is there for: to repair failed CI, or a change that review triage sent back."),
    ("title", "The title of the issue."),
    ("triage_run", "The text of verdict_triage_run. Empty if the verdict has no link."),
    ("underneath", "The number of the pull request that this one is stacked on."),
    ("watch_minutes", "The number of minutes between the aeon's checks."),
    ("why", "Why the agent needs an answer."),
    ("window_minutes", "The number of minutes before egregore stops the stalled agent."),
    (
        "work",
        "The issue or pull request that the agent works on. It can name both, such as pull request #12 and issue #86.",
    ),
    ("workflow_name", "The name of the CI workflow that failed."),
    ("worktree", "The folder that holds the agent's copy of the project."),
];

/// What each baseline skill holds, for the operator.
pub const SKILLS: &[(&str, &str)] = &[
    (
        "implementation-flow",
        "The steps from an issue to a pull request: create a branch, commit, run the project's checks, open the pull \
         request, and file follow-up issues. Also says when to stop and ask you.",
    ),
    (
        "branch-standards",
        "The pattern for branch names: egregore/, the issue number, and a short name, such as \
         egregore/42-extract-triage-engine.",
    ),
    (
        "commit-standards",
        "The format for commit messages: type(scope): subject. Lists the allowed types and the rules for the subject \
         and body.",
    ),
    (
        "pr-authoring",
        "What to check before a pull request opens, how to write its title and description, and the template for the \
         description.",
    ),
    (
        "issue-authoring",
        "How to write an issue. The author names the source of each statement, and lists every choice that you have \
         not made under Open.",
    ),
    (
        "mending",
        "Which problems to record as snags, such as a failed tool, a missing command, or wrong docs, and the egregore \
         snag command that records them.",
    ),
    ("humanize", "The words and sentence patterns that mark text as written by a model, and how to cut them."),
    (
        "humanize-technical",
        "How to write documentation, issues, and code comments: structure, sentence length, and word choice.",
    ),
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{PLACEHOLDERS, PROMPTS, Prompt, SKILLS};
    use crate::environment::baseline_skills;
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
    fn every_placeholder_of_a_prompt_has_a_meaning_and_no_meaning_is_left_over() {
        // Setup
        let written = |prompt: &'static Prompt| {
            prompt.text.split("{{").skip(1).filter_map(|rest| rest.split_once("}}").map(|(name, _)| name))
        };

        // Execute
        let used: BTreeSet<&str> = PROMPTS.iter().flat_map(written).collect();

        // Assert
        assert_eq!(PLACEHOLDERS.iter().map(|(name, _)| *name).collect::<BTreeSet<_>>(), used);
    }

    #[test]
    fn a_prompt_that_is_part_of_another_names_one_that_exists() {
        // Execute
        let holders: Vec<&str> = PROMPTS.iter().filter_map(|prompt| prompt.part_of).collect();

        // Assert
        assert!(!holders.is_empty());
        for holder in holders {
            assert!(Prompt::named(holder).is_some(), "{holder}");
        }
    }

    #[test]
    fn every_baseline_skill_has_a_text_for_the_operator() {
        // Execute
        let given: BTreeSet<&str> = Role::ALL.iter().flat_map(baseline_skills).map(|skill| skill.name).collect();

        // Assert
        assert_eq!(SKILLS.iter().map(|(name, _)| *name).collect::<BTreeSet<_>>(), given);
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
        assert_eq!(readers, [[true, true, true, false], [false; 4]]);
    }
}
