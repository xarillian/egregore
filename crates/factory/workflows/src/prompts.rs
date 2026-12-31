//! Dispatch prompt templates and named section assembly.

use std::path::Path;

use egregore_factory_rules::adversarial_review::{ChangeReview, ClaimedChange};
use egregore_factory_rules::config::is_slash_command;
use egregore_factory_rules::daemon::comment_handover::{CommentBatch, CommentSignature, format_comment_entries};
use egregore_factory_rules::daemon::conflict_handover::ConflictRepair;
use egregore_factory_rules::daemon::effect::SpecDenial;
use egregore_factory_rules::daemon::review_moves::ReviewsSoFar;
use egregore_factory_rules::daemon::stall::earlier_agent_report;
use egregore_factory_rules::daemon::{CiRepairCandidate, FailedCheck, RepairCause};
use egregore_factory_rules::ports::{IssueId, JobLog, OpenPullRequest, RepoId, StalledRun};
use egregore_factory_rules::template::fill;
use egregore_factory_rules::text::fence_for;
use egregore_factory_rules::triage::review_rules::sent_back_findings;

const DECISIONS_SECTION: &str = include_str!("prompts/decisions_prompt.md").trim_ascii_end();
const DAEMON_KICKOFF_PROMPT_TEMPLATE: &str = include_str!("prompts/daemon_kickoff_prompt.md");
const DAEMON_SPEC_PROMPT_TEMPLATE: &str = include_str!("prompts/daemon_spec_prompt.md");
const CI_REPAIR_PROMPT_TEMPLATE: &str = include_str!("prompts/ci_repair_prompt.md");
const WORKFLOW_REPAIR_FAILURE: &str = include_str!("prompts/ci_repair_workflow_failure.md").trim_ascii_end();
const LINT_REPAIR_FAILURE: &str = include_str!("prompts/ci_repair_lint_failure.md").trim_ascii_end();
const SENT_BACK: &str = include_str!("prompts/ci_repair_sent_back.md").trim_ascii_end();
const OPERATOR_SENT_BACK: &str = include_str!("prompts/ci_repair_operator_sent_back.md").trim_ascii_end();
const COMMENT_HANDOVER_PROMPT_TEMPLATE: &str = include_str!("prompts/comment_handover_prompt.md");
const CONFLICT_REPAIR_PROMPT_TEMPLATE: &str = include_str!("prompts/conflict_repair_prompt.md");
const STALLED_REPAIR_PROMPT_TEMPLATE: &str = include_str!("prompts/stalled_repair_prompt.md");
const STALLED_AGENT_SECTION: &str = include_str!("prompts/stalled_agent_section.md").trim_ascii_end();
const DENIED_SPEC_SECTION: &str = include_str!("prompts/denied_spec_section.md").trim_ascii_end();
const KICKOFF_SPEC_SECTION: &str = include_str!("prompts/kickoff_spec_section.md").trim_ascii_end();
const KICKOFF_REVIEW_PASSES_SECTION: &str = include_str!("prompts/kickoff_review_passes_section.md").trim_ascii_end();
const KICKOFF_ADVERSARIAL_REVIEW_SECTION: &str =
    include_str!("prompts/kickoff_adversarial_review_section.md").trim_ascii_end();
const KICKOFF_REVIEWS_SO_FAR_SECTION: &str = include_str!("prompts/kickoff_reviews_so_far_section.md").trim_ascii_end();
const REVIEWER_PROMPT_TEMPLATE: &str = include_str!("prompts/reviewer_prompt.md");
const REVIEWER_SPEC_SECTION: &str = include_str!("prompts/reviewer_spec_section.md").trim_ascii_end();
/// Tells a spec agent where `egregore spec submit` stores its spec.
const SPEC_LANDING: &str = include_str!("prompts/spec_landing.md").trim_ascii_end();
const PULL_REQUEST_MARKERS: &str = include_str!("prompts/pull_request_markers.md").trim_ascii_end();

/// Whether another agent reviews a change before its pull request opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdversarialReview<'a> {
    Off,
    /// The change has no review yet.
    On,
    /// The agent takes over a change that has these reviews.
    TakenOver(&'a ReviewsSoFar),
}

/// Inputs for rendering an implementing or spec agent kickoff prompt.
pub(crate) struct KickoffContext<'a> {
    pub repo: &'a RepoId,
    pub issue_id: &'a IssueId,
    pub title: &'a str,
    pub description: &'a str,
    pub worktree: &'a Path,
    pub branch: &'a str,
    pub default_branch: &'a str,
    pub review_passes: &'a [String],
    pub spec_ref: Option<(&'a str, &'a str)>,
    /// Ruling a spec agent answers with a new revision of the spec in `spec_ref`.
    pub denial: Option<&'a SpecDenial>,
    /// The `## Earlier agent` section of an agent that takes over the work of a stalled one.
    pub earlier_agent: Option<&'a str>,
    pub adversarial_review: AdversarialReview<'a>,
    /// What the agent ends each forge comment with.
    pub signature: &'a CommentSignature,
}

impl KickoffContext<'_> {
    /// Returns what the agent does once its change is finished and verified.
    fn step_after_self_review(&self) -> &'static str {
        match self.adversarial_review {
            AdversarialReview::TakenOver(_) => "go on as `## Reviews so far` says.",
            AdversarialReview::On => "have the change reviewed as `## Adversarial review` says.",
            AdversarialReview::Off => "open the pull request.",
        }
    }
}

/// Inputs for rendering the prompt of a reviewer.
pub(crate) struct ReviewerContext<'a> {
    pub review: &'a ChangeReview,
    pub title: &'a str,
    pub description: &'a str,
    /// The copy of the reviewed commit.
    pub copy: &'a Path,
    /// The commit at which the change left the default branch.
    pub base: &'a str,
    /// The instructions of the project for its reviewers.
    pub steps: &'a [String],
    pub spec_ref: Option<(&'a str, &'a str)>,
}

/// Assembles the prompt of a reviewer from `ctx`.
#[must_use]
pub(crate) fn assemble_reviewer_prompt(ctx: &ReviewerContext<'_>) -> String {
    let ClaimedChange { repo, issue, .. } = &ctx.review.id.change;
    let issue_id = issue.to_string();
    let spec = ctx.spec_ref.map_or_else(String::new, |(spec_ref, spec)| {
        format!("{}\n\n", fill(REVIEWER_SPEC_SECTION, &[("spec_ref", spec_ref), ("spec", spec.trim())]))
    });
    fill(
        REVIEWER_PROMPT_TEMPLATE,
        &[
            ("number", &ctx.review.id.number.to_string()),
            ("issue_id", &issue_id),
            ("issue_arg", &issue.command_arg()),
            ("repo", &repo.to_string()),
            ("worktree", &ctx.copy.display().to_string()),
            ("title", ctx.title),
            ("base", ctx.base),
            ("commit", &ctx.review.commit),
            ("steps", &render_steps(ctx.steps)),
            ("spec", &spec),
            ("description", ctx.description.trim()),
        ],
    )
}

/// Renders the `## Reviews so far` section for the agent that takes over the change for `issue_arg`.
fn render_reviews_so_far(issue_arg: &str, reviews: &ReviewsSoFar) -> String {
    let values = [("issue_arg", issue_arg), ("next_step", &reviews.next_step), ("findings", &reviews.findings)];
    fill(KICKOFF_REVIEWS_SO_FAR_SECTION, &values)
}

/// Renders the `## Spec` section for a spec stored in `egregore.db`.
#[must_use]
pub(crate) fn render_spec_section(spec_ref: &str, spec: &str) -> String {
    fill(KICKOFF_SPEC_SECTION, &[("spec_ref", spec_ref), ("spec", spec)])
}

/// Renders the `## Denied spec` section for a stored spec and the denial of it.
#[must_use]
fn render_denied_spec_section(spec_ref: &str, spec: &str, denial: &SpecDenial) -> String {
    let values = [("spec_ref", spec_ref), ("spec", spec), ("by", &denial.ruling.by), ("reason", denial.reason())];
    fill(DENIED_SPEC_SECTION, &values)
}

/// Renders the `## Self-review` section for the steps in `passes`, done on the change against `default_branch`.
#[must_use]
fn render_review_passes_section(default_branch: &str, passes: &[String], next_step: &str) -> String {
    let values = [("default_branch", default_branch), ("passes", &render_steps(passes)), ("next_step", next_step)];
    fill(KICKOFF_REVIEW_PASSES_SECTION, &values)
}

fn render_steps(steps: &[String]) -> String {
    steps.iter().map(|step| render_review_step(step)).collect::<Vec<_>>().join("\n")
}

/// Renders one step of a review as a list item, with a slash command in code font and an instruction in words as it is.
fn render_review_step(step: &str) -> String {
    if is_slash_command(step) { format!("- `{step}`") } else { format!("- {step}") }
}

/// Assembles the implementing agent kickoff prompt from `ctx`.
#[must_use]
pub(crate) fn assemble_kickoff_prompt(ctx: &KickoffContext<'_>) -> String {
    let mut rendered = fill_issue_template(DAEMON_KICKOFF_PROMPT_TEMPLATE, ctx);
    let mut extras: Vec<String> = ctx.earlier_agent.map(str::to_owned).into_iter().collect();
    if let AdversarialReview::TakenOver(reviews) = ctx.adversarial_review {
        extras.push(render_reviews_so_far(&ctx.issue_id.command_arg(), reviews));
    }
    if let Some((spec_ref, text)) = ctx.spec_ref {
        extras.push(render_spec_section(spec_ref, text));
    }
    if !ctx.review_passes.is_empty() {
        extras.push(render_review_passes_section(ctx.default_branch, ctx.review_passes, ctx.step_after_self_review()));
    }
    if ctx.adversarial_review == AdversarialReview::On {
        extras.push(fill(KICKOFF_ADVERSARIAL_REVIEW_SECTION, &[("issue_arg", &ctx.issue_id.command_arg())]));
    }
    insert_before_issue_description(&mut rendered, &extras);
    rendered
}

/// Assembles the spec agent kickoff prompt from `ctx`.
#[must_use]
pub(crate) fn assemble_spec_prompt(ctx: &KickoffContext<'_>) -> String {
    let mut rendered = fill_issue_template(DAEMON_SPEC_PROMPT_TEMPLATE, ctx);
    let mut extras: Vec<String> = ctx.earlier_agent.map(str::to_owned).into_iter().collect();
    if let (Some((spec_ref, spec)), Some(denial)) = (ctx.spec_ref, ctx.denial) {
        extras.push(render_denied_spec_section(spec_ref, spec, denial));
    }
    insert_before_issue_description(&mut rendered, &extras);
    rendered
}

/// Assembles the repair prompt for `candidate`, including cleaned tails for any `logs`.
#[must_use]
pub(crate) fn assemble_ci_repair_prompt(
    candidate: &CiRepairCandidate,
    worktree: &Path,
    signature: &CommentSignature,
    logs: &[JobLog],
) -> String {
    let (task, failure, inspect) = match &candidate.cause {
        RepairCause::Check(FailedCheck { workflow_name, run_url, lints: None, .. }) => (
            "Repair Failed CI",
            workflow_failure(workflow_name, run_url, logs),
            "Inspect the workflow failure and repository checks locally",
        ),
        RepairCause::Check(FailedCheck { run_url, lints: Some(lints), .. }) => (
            "Repair Failed CI",
            fill(LINT_REPAIR_FAILURE, &[("run_url", run_url), ("findings", &lints.findings())]),
            "Read what each failed lint names",
        ),
        RepairCause::SentBack(verdict) => (
            "Answer Review Triage",
            fill(
                SENT_BACK,
                &[
                    ("findings", sent_back_findings(verdict)),
                    ("repo", &candidate.repo.to_string()),
                    ("pr_number", &candidate.pr_number.to_string()),
                ],
            ),
            "Read each rule that sent the change back",
        ),
        RepairCause::SentBackByOperator(sent) => (
            "Answer the Operator",
            fill(OPERATOR_SENT_BACK, &[("head_sha", &candidate.head_sha), ("findings", sent.findings())]),
            "Read the reviews and comments on the pull request",
        ),
    };
    fill(
        CI_REPAIR_PROMPT_TEMPLATE,
        &[
            ("task", task),
            ("decisions", DECISIONS_SECTION),
            ("pull_request_markers", PULL_REQUEST_MARKERS),
            ("agent_marker", &signature.in_code_block()),
            ("pr_number", &candidate.pr_number.to_string()),
            ("repo", &candidate.repo.to_string()),
            ("worktree", &worktree.display().to_string()),
            ("branch", &candidate.head_ref),
            ("head_sha", &candidate.head_sha),
            ("failure", &failure),
            ("inspect", inspect),
        ],
    )
}

fn workflow_failure(workflow_name: &str, run_url: &str, logs: &[JobLog]) -> String {
    let failed_job_logs = if logs.is_empty() { String::new() } else { format!("\n\n{}", render_failed_job_logs(logs)) };
    fill(
        WORKFLOW_REPAIR_FAILURE,
        &[("workflow_name", workflow_name), ("run_url", run_url), ("failed_job_logs", &failed_job_logs)],
    )
}

fn render_failed_job_logs(logs: &[JobLog]) -> String {
    let mut out = String::from(
        "## Failed job logs\n\n\
         The end of each failed job's log, without timestamps or colour codes. Read the full log at the failed run \
         only when this is not enough.",
    );
    for log in logs {
        let fence = fence_for(&log.tail);
        out.push_str("\n\n### ");
        out.push_str(&log.job_name);
        out.push_str("\n\n");
        out.push_str(&fence);
        out.push_str("text\n");
        out.push_str(&log.tail);
        if !log.tail.is_empty() {
            out.push('\n');
        }
        out.push_str(&fence);
    }
    out
}

/// Assembles the conflict resolution prompt for `conflict`.
#[must_use]
pub(crate) fn assemble_conflict_repair_prompt(
    conflict: &ConflictRepair,
    worktree: &Path,
    signature: &CommentSignature,
) -> String {
    fill(
        CONFLICT_REPAIR_PROMPT_TEMPLATE,
        &[
            ("pull_request_markers", PULL_REQUEST_MARKERS),
            ("agent_marker", &signature.in_code_block()),
            ("pr_number", &conflict.pr_number.to_string()),
            ("repo", &conflict.repo.to_string()),
            ("worktree", &worktree.display().to_string()),
            ("branch", &conflict.head_ref),
            ("head_sha", &conflict.head_sha),
            ("default_branch", &conflict.default_branch),
            ("default_tip", &conflict.default_tip),
        ],
    )
}

/// Renders the `## Earlier agent` section for the agent that takes over from `stalled`, with the operator's `note`.
#[must_use]
pub(crate) fn render_earlier_agent_section(stalled: &StalledRun, note: Option<&str>) -> String {
    let note = note.map_or_else(String::new, |note| format!("\n\nThe operator wrote to you:\n\n{note}"));
    fill(STALLED_AGENT_SECTION, &[("report", &earlier_agent_report(stalled)), ("note", &note)])
}

/// Assembles the prompt of the agent that continues the repair of `pr` in `repo`, with the `## Earlier agent` section.
#[must_use]
pub(crate) fn assemble_stalled_repair_prompt(
    repo: &RepoId,
    pr: &OpenPullRequest,
    earlier_agent: &str,
    worktree: &Path,
    signature: &CommentSignature,
) -> String {
    fill(
        STALLED_REPAIR_PROMPT_TEMPLATE,
        &[
            ("decisions", DECISIONS_SECTION),
            ("pull_request_markers", PULL_REQUEST_MARKERS),
            ("agent_marker", &signature.in_code_block()),
            ("pr_number", &pr.number.to_string()),
            ("repo", &repo.to_string()),
            ("worktree", &worktree.display().to_string()),
            ("branch", &pr.head_ref),
            ("head_sha", &pr.head_sha),
            ("earlier_agent", earlier_agent),
        ],
    )
}

/// Assembles the comment handover prompt for `batch`.
#[must_use]
pub(crate) fn assemble_comment_handover_prompt(
    batch: &CommentBatch,
    worktree: &Path,
    signature: &CommentSignature,
) -> String {
    fill(
        COMMENT_HANDOVER_PROMPT_TEMPLATE,
        &[
            ("target", &batch.work.describe()),
            ("repo", &batch.repo.to_string()),
            ("worktree", &worktree.display().to_string()),
            ("branch", &batch.branch),
            ("pull_request_markers", PULL_REQUEST_MARKERS),
            ("agent_marker", &signature.in_code_block()),
            ("comments", &format_comment_entries(&batch.comments)),
        ],
    )
}

fn fill_issue_template(template: &str, ctx: &KickoffContext<'_>) -> String {
    let issue_id = ctx.issue_id.to_string();
    fill(
        template,
        &[
            ("spec_landing", SPEC_LANDING),
            ("decisions", DECISIONS_SECTION),
            ("pull_request_markers", PULL_REQUEST_MARKERS),
            ("agent_marker", &ctx.signature.in_code_block()),
            ("issue_id", &issue_id),
            ("issue_arg", &ctx.issue_id.command_arg()),
            ("repo", &ctx.repo.to_string()),
            ("worktree", &ctx.worktree.display().to_string()),
            ("branch", ctx.branch),
            ("default_branch", ctx.default_branch),
            ("title", ctx.title),
            ("description", ctx.description.trim()),
        ],
    )
}

fn insert_before_issue_description(rendered: &mut String, extras: &[String]) {
    if extras.is_empty() {
        return;
    }
    let section = extras.join("\n\n");
    if let Some((before, after)) = rendered.split_once("## Issue description") {
        *rendered = format!("{before}{section}\n\n## Issue description{after}");
    } else {
        rendered.push_str("\n\n");
        rendered.push_str(&section);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_factory_rules::daemon::comment_handover::{AgentMarker, BranchWork, CommentBatch, CommentSignature};
    use egregore_factory_rules::daemon::conflict_handover::ConflictRepair;
    use egregore_factory_rules::daemon::repair_fingerprint::RepairFingerprint;
    use egregore_factory_rules::daemon::review_moves::ReviewsSoFar;
    use egregore_factory_rules::fingerprint::Fingerprint;
    use egregore_factory_rules::ports::{CommentKind, CommentTarget, ForgeComment, IssueId, RepoId};

    use super::{
        AdversarialReview, DECISIONS_SECTION, KickoffContext, PULL_REQUEST_MARKERS, SPEC_LANDING,
        assemble_comment_handover_prompt, assemble_conflict_repair_prompt, assemble_kickoff_prompt,
        assemble_spec_prompt, render_review_passes_section, render_spec_section,
    };

    /// Issue #12 of `acme/factory`, titled "Add a flag".
    struct Issue {
        repo: RepoId,
        id: IssueId,
        signature: CommentSignature,
    }

    fn signed_by_opus(marker: AgentMarker) -> CommentSignature {
        CommentSignature::new("Written by {{model}}.\n", Some("opus"), marker)
    }

    /// Returns the sentence and code block that ask for the signature of the agent that `marker` names.
    fn asks_to_sign(marker: &str) -> String {
        format!(
            "nd every comment you post on the git forge with this text:\n\n```\nWritten by opus.\n\n<!-- \
             egregore:agent {marker} -->\n```\n"
        )
    }

    fn issue() -> Issue {
        let id = IssueId::GitHub(12);
        let signature = signed_by_opus(AgentMarker::for_issue(&id));
        Issue { repo: RepoId::parse("acme/factory").expect("slug"), id, signature }
    }

    impl Issue {
        /// Returns the kickoff of this issue in a worktree off `trunk`, with no self-review steps or spec.
        fn kickoff<'a>(&'a self, description: &'a str) -> KickoffContext<'a> {
            KickoffContext {
                repo: &self.repo,
                issue_id: &self.id,
                title: "Add a flag",
                description,
                worktree: Path::new("/work/acme-12"),
                branch: "egregore/12-flag",
                default_branch: "trunk",
                review_passes: &[],
                spec_ref: None,
                denial: None,
                earlier_agent: None,
                adversarial_review: AdversarialReview::Off,
                signature: &self.signature,
            }
        }
    }

    #[test]
    fn named_dispatch_sections_render_without_unfilled_placeholders() {
        // Execute
        let spec = render_spec_section("spec-1 rev 1", "1. Step one.");
        let passes = render_review_passes_section(
            "main",
            &["/simplify".to_owned(), "Review the change for bugs.".to_owned(), "/code-review".to_owned()],
            "open the pull request.",
        );

        // Assert
        assert!(DECISIONS_SECTION.contains("egregore divine ask"), "{DECISIONS_SECTION}");
        assert!(DECISIONS_SECTION.contains("egregore divine approval --file"), "{DECISIONS_SECTION}");
        assert!(!DECISIONS_SECTION.contains("{{"), "{DECISIONS_SECTION}");

        assert!(spec.starts_with("## Spec"), "{spec}");
        assert!(spec.contains("`spec-1 rev 1`"), "{spec}");
        assert!(spec.contains("1. Step one."), "{spec}");
        assert!(!spec.contains("{{"), "{spec}");

        assert!(passes.starts_with("## Self-review"), "{passes}");
        assert!(passes.contains("`main`"), "{passes}");
        assert!(passes.contains("- `/simplify`\n- Review the change for bugs.\n- `/code-review`"), "{passes}");
        assert!(!passes.contains("{{"), "{passes}");

        assert!(SPEC_LANDING.contains("egregore.db"), "{SPEC_LANDING}");
        assert!(!SPEC_LANDING.contains("{{"), "{SPEC_LANDING}");
    }

    #[test]
    fn kickoff_prompt_opens_the_pull_request_without_waiting_on_lints() {
        let issue = issue();

        let prompt = assemble_kickoff_prompt(&issue.kickoff(""));

        assert!(
            prompt.contains(
                "Open a single pull request (a merge request on GitLab) closing #12 with `egregore pr open`."
            ),
            "{prompt}"
        );
        assert!(prompt.contains("`egregore lint --base origin/trunk`"), "{prompt}");
        assert!(prompt.contains("runs them in its `Lints` job"), "{prompt}");
        assert!(!prompt.contains("until every lint passes"), "{prompt}");
        assert!(prompt.contains(&asks_to_sign("issue-12")), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_checks_the_default_branch_first_and_resolves_an_already_solved_issue() {
        let issue = issue();

        let prompt = assemble_kickoff_prompt(&issue.kickoff("Add a flag."));

        let check = prompt.find("## Check whether the issue is already solved").expect("check section");
        let implement = prompt.find("Load and follow `implementation-flow`").expect("implementation steps");
        assert!(check < implement, "the check comes before implementing: {prompt}");
        assert!(prompt.contains("Run `git fetch origin trunk` and inspect `origin/trunk`"), "{prompt}");
        assert!(prompt.contains("evidence that satisfies it"), "{prompt}");
        assert!(prompt.contains("`egregore issue resolve 12 --file <path>`"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_spec_prompt_asks_for_a_described_file_tree_as_a_starting_point() {
        // Setup
        let issue = issue();

        // Execute
        let prompt = assemble_spec_prompt(&issue.kickoff("Add a flag."));

        // Assert
        assert!(
            prompt.contains(
                "A file tree holding the files the change touches and any related files you judge important to it."
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains(
                "Give each file a line that says why it is there and names the functions, types, or tests involved."
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains(
                "The tree is a starting point, and the implementing agent reads beyond it when the work needs it."
            ),
            "{prompt}"
        );
        assert!(!prompt.contains("the modules to change"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_spec_prompt_asks_for_design_fit_full_coverage_and_named_additions() {
        // Setup
        let issue = issue();

        // Execute
        let prompt = assemble_spec_prompt(&issue.kickoff("Add a flag."));

        // Assert
        for expected in [
            "read the project's design documents",
            "Cover everything the issue's purpose needs",
            "What the spec adds beyond the acceptance criteria, and why",
        ] {
            assert!(prompt.contains(expected), "missing {expected:?} in:\n{prompt}");
        }
        assert!(!prompt.contains("Stay within the issue's scope"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_treats_the_spec_file_tree_as_a_starting_point() {
        // Setup
        let issue = issue();

        // Execute
        let prompt = assemble_kickoff_prompt(&issue.kickoff("Add a flag."));

        // Assert
        assert!(
            prompt.contains("Treat its file tree as a starting point, and read beyond it when the work needs it."),
            "{prompt}"
        );
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_builds_the_additions_of_the_spec_or_says_why_it_left_one_out() {
        // Setup
        let issue = issue();
        let specced =
            KickoffContext { spec_ref: Some(("spec-1 rev 1", "1. Step one.")), ..issue.kickoff("Add a flag.") };

        // Execute
        let prompt = assemble_kickoff_prompt(&specced);

        // Assert
        for expected in [
            "The issue is done when it meets its acceptance criteria and has the additions that this spec names.",
            "Build each addition, or list it in the pull request description, under the heading that the template has for \
             departures or beside the summary, with the reason",
            "that the spec names as an addition, or that the change cannot do without",
        ] {
            assert!(prompt.contains(expected), "missing {expected:?} in:\n{prompt}");
        }
        assert!(!prompt.contains("Avoid adding scope"), "{prompt}");
    }

    #[test]
    fn an_issue_whose_spec_names_an_addition_that_is_not_built_is_not_already_solved() {
        // Setup
        let issue = issue();

        // Execute
        let prompt = assemble_kickoff_prompt(&issue.kickoff("Add a flag."));

        // Assert
        let check = prompt.split_once("## Implementation").map(|(before, _)| before).unwrap_or_default();
        for expected in [
            "against every addition that a `## Spec` section below names",
            "A criterion or an addition that holds only in part is not met.",
            "listing each acceptance criterion and each addition",
        ] {
            assert!(check.contains(expected), "missing {expected:?} in:\n{check}");
        }
    }

    #[test]
    fn the_implementing_agent_loads_commit_and_pr_skills_when_needed() {
        // Setup
        let issue = issue();

        // Execute
        let prompt = assemble_kickoff_prompt(&issue.kickoff("Add a flag."));

        // Assert
        let flow = prompt.find("Load and follow `implementation-flow` at the start.").expect("flow at start");
        let commit = prompt.find("Load `commit-standards` before your first commit").expect("commit skill");
        let pr = prompt.find("load `pr-authoring` before you open the pull request.").expect("pr skill");
        assert!(flow < commit && commit < pr, "skills load in workflow order: {prompt}");
        assert!(
            !prompt.contains("Load and follow `implementation-flow`, `commit-standards`, and `pr-authoring`."),
            "{prompt}"
        );
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn kickoff_prompt_reserves_egregore_ask_for_functional_questions() {
        let issue = issue();

        let prompt = assemble_kickoff_prompt(&issue.kickoff(""));

        let decide = prompt
            .find("Make implementation, tooling, and verification choices yourself")
            .expect("agent decides by default");
        let ask = prompt.find("To ask a question, run `egregore divine ask").expect("ask syntax");
        assert!(decide < ask, "deciding comes before asking: {prompt}");
        assert!(prompt.contains("Decisions are local to this issue and do not carry over across issues."), "{prompt}");
        assert!(prompt.contains("rather than recording them in the ledger"), "{prompt}");
        assert!(prompt.contains("note non-obvious ones in the pull request description"), "{prompt}");
        assert!(prompt.contains("genuine product or behavioral ambiguity"), "{prompt}");
        assert!(prompt.contains("would be surprised by what the software does"), "{prompt}");
        assert!(prompt.contains("so review triage holds it for the maintainer"), "{prompt}");
        assert!(prompt.contains("Finish any unrelated part of the work, then end your turn."), "{prompt}");
        assert!(!prompt.contains("ask about every decision"), "{prompt}");
        assert!(!prompt.contains("the moment a new decision comes up"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_keeps_the_fingerprint_marker_that_egregore_open_writes() {
        let prompt = assemble_kickoff_prompt(&issue().kickoff(""));

        assert!(
            prompt.contains("`egregore pr open` appends an `egregore:fingerprint` marker to the pull request body"),
            "{prompt}"
        );
        assert!(prompt.contains(PULL_REQUEST_MARKERS), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_leaves_its_pull_request_open_and_never_merges_it() {
        let issue = issue();

        let prompt = assemble_kickoff_prompt(&issue.kickoff(""));

        assert!(prompt.contains("Leave the pull request open once created"), "{prompt}");
        let prompt_lowercase = prompt.to_lowercase();
        assert!(!prompt_lowercase.contains("may merge"), "{prompt}");
        assert!(!prompt_lowercase.contains("merge it yourself"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_ends_its_turn_once_its_pull_request_is_open_so_it_gives_up_its_slot() {
        let issue = issue();

        let prompt = assemble_kickoff_prompt(&issue.kickoff(""));

        assert!(
            prompt.contains(
                "end your turn immediately instead of watching CI or review triage. Egregore messages you when CI \
                 fails, review triage changes its verdict, or someone comments."
            ),
            "{prompt}"
        );
    }

    #[test]
    fn the_kickoff_prompt_lists_the_review_passes_it_is_given_and_no_prompt_mentions_an_agent() {
        // Setup
        let issue = issue();
        let passes = ["/simplify".to_owned(), "/code-review xhigh".to_owned()];
        let quiet = issue.kickoff("Add flag.");
        let with_passes = KickoffContext { review_passes: &passes, ..issue.kickoff("Add flag.") };

        // Execute
        let prompts = [&with_passes, &quiet].map(assemble_kickoff_prompt);
        let spec = assemble_spec_prompt(&quiet);

        // Assert
        assert!(prompts[0].contains("## Self-review"), "{}", prompts[0]);
        assert!(!prompts[1].contains("## Self-review"), "{}", prompts[1]);
        assert!(!prompts[0].contains("`@") && !spec.contains("`@"), "no prompt mentions an agent");
        assert!(spec.contains("only once the spec is approved"), "{spec}");
    }

    #[test]
    fn the_implementing_agent_runs_review_passes_before_it_opens_the_pull_request() {
        let issue = issue();
        let passes = ["/simplify".to_owned(), "/code-review xhigh".to_owned()];
        let kickoff = KickoffContext { review_passes: &passes, ..issue.kickoff("Add flag.") };

        let prompt = assemble_kickoff_prompt(&kickoff);

        let lead_in = prompt.find("Before you open the pull request, do these steps in order").expect("lead-in");
        let simplify = prompt.find("- `/simplify`").expect("simplify pass");
        let code_review = prompt.find("- `/code-review xhigh`").expect("code-review pass");
        let reopen = prompt.find("then open the pull request.").expect("open after passes");
        assert!(lead_in < simplify && simplify < code_review && code_review < reopen, "{prompt}");
        assert!(prompt.contains("the whole change your branch makes against `trunk`"), "{prompt}");
        assert!(prompt.contains("and fix what each one finds"), "{prompt}");
        assert!(!prompt.contains("Once the pull request is open and CI is green"), "{prompt}");
    }

    /// Returns the sections that the kickoff prompt of `kickoff` adds before the issue description.
    fn added_sections(kickoff: &KickoffContext<'_>) -> String {
        let prompt = assemble_kickoff_prompt(kickoff);
        let (_, sections) = prompt.split_once("## Self-review").expect("self-review");
        let (added, _) = sections.split_once("## Issue description").expect("description");
        added.to_owned()
    }

    #[test]
    fn with_the_adversarial_review_off_the_kickoff_prompt_is_unchanged() {
        // Setup
        let issue = issue();
        let passes = ["/simplify".to_owned()];
        let kickoff = KickoffContext { review_passes: &passes, ..issue.kickoff("Add flag.") };

        // Execute
        let added = added_sections(&kickoff);

        // Assert
        assert_eq!(
            added,
            "\n\nBefore you open the pull request, do these steps in order on the whole change your branch \
             makes against `trunk`, and fix what each one finds:\n- `/simplify`\n\nRerun the project's verification \
             after those fixes, then open the pull request.\n\n"
        );
    }

    #[test]
    fn with_the_step_on_the_agent_has_its_change_reviewed_after_its_own_review() {
        // Setup
        let issue = issue();
        let passes = ["/simplify".to_owned()];
        let kickoff = KickoffContext {
            review_passes: &passes,
            adversarial_review: AdversarialReview::On,
            ..issue.kickoff("Add flag.")
        };

        // Execute
        let added = added_sections(&kickoff);

        // Assert
        let (own, adversarial) = added.split_once("## Adversarial review\n").expect("the section");
        assert!(own.ends_with("then have the change reviewed as `## Adversarial review` says.\n\n"), "{own}");
        for line in
            ["`egregore review request 12`", "egregore review answer 12 --finding <id> --declined", "are advice"]
        {
            assert!(adversarial.contains(line), "{line}: {adversarial}");
        }
        assert!(!added.contains("{{"), "{added}");
    }

    #[test]
    fn an_agent_that_takes_a_reviewed_change_over_goes_on_where_its_reviews_stand() {
        // Setup
        let issue = issue();
        let passes = ["/simplify".to_owned()];
        let reviews = ReviewsSoFar {
            next_step: "Run the next review.".to_owned(),
            findings: "### 1.1 It panics\n\nAnswer: no answer yet\n\nIn lib.rs:7.".to_owned(),
        };
        let kickoff = KickoffContext {
            review_passes: &passes,
            adversarial_review: AdversarialReview::TakenOver(&reviews),
            ..issue.kickoff("Add flag.")
        };

        // Execute
        let prompt = assemble_kickoff_prompt(&kickoff);

        // Assert
        for text in ["Run the next review.", "### 1.1 It panics", "then go on as `## Reviews so far` says."] {
            assert!(prompt.contains(text), "{text}: {prompt}");
        }
        assert!(!prompt.contains("## Adversarial review"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_reads_the_issue_description_spec_section_included() {
        let issue = issue();
        let description =
            "# Description\n\nAdd a flag.\n\n<details><summary>Spec</summary>\n\n1. Edit {{title}}.\n</details>";

        let prompt = assemble_kickoff_prompt(&issue.kickoff(description));

        assert!(prompt.ends_with(&format!("## Issue description\n\n{description}\n")), "{prompt}");
        assert!(prompt.contains("1. Edit {{title}}."), "a description keeps its own braces: {prompt}");
    }

    #[test]
    fn kickoff_and_spec_prompts_treat_review_size_limits_as_hold_reasons_never_targets() {
        let issue = issue();
        let kickoff = issue.kickoff("Add a flag.");

        let prompts = [assemble_kickoff_prompt(&kickoff), assemble_spec_prompt(&kickoff)];

        for prompt in prompts {
            assert!(
                prompt.contains("route the pull request to the maintainer")
                    || prompt.contains("hold reasons for the maintainer"),
                "{prompt}"
            );
            assert!(prompt.contains("Never split, trim, compress"), "{prompt}");
        }
    }

    #[test]
    fn the_spec_agent_submits_its_spec_or_a_block_for_the_bare_issue_number() {
        let issue = issue();

        let prompt = assemble_spec_prompt(&issue.kickoff("Add a flag."));

        assert!(prompt.starts_with("# Spec #12 (acme/factory)"), "{prompt}");
        assert!(prompt.contains("`egregore spec submit 12 --file <path>`"), "{prompt}");
        assert!(prompt.contains("`egregore spec submit 12 --blocked \"<reason>\"`"), "{prompt}");
        assert!(prompt.ends_with("## Issue description\n\nAdd a flag.\n"), "{prompt}");
    }

    #[test]
    fn the_conflict_prompt_names_the_pull_request_both_heads_and_the_agents_marker() {
        // Setup
        let conflict = ConflictRepair {
            repo: RepoId::parse("acme/app").expect("slug"),
            pr_number: 7,
            title: "Fix 7".to_owned(),
            head_sha: "sha-7".to_owned(),
            head_ref: "egregore/issue-7".to_owned(),
            default_branch: "main".to_owned(),
            default_tip: "tip-sha".to_owned(),
            checkout: None,
            attempt: 1,
            fingerprint: RepairFingerprint::Stored(Fingerprint::parse("fx-abc123").expect("fingerprint")),
            issue: None,
        };
        let signature = signed_by_opus(AgentMarker::for_issue(&IssueId::GitHub(7)));

        // Execute
        let prompt = assemble_conflict_repair_prompt(&conflict, Path::new("/wt/issue-7"), &signature);

        // Assert
        assert!(prompt.starts_with("# Resolve Conflicts on PR #7 (acme/app)"), "{prompt}");
        assert!(prompt.contains("run `egregore pr merge-default tip-sha`"), "{prompt}");
        assert!(
            prompt.contains(
                "You are in `/wt/issue-7` on branch `egregore/issue-7`. The pull request's pushed head is `sha-7`."
            ),
            "{prompt}"
        );
        assert!(prompt.contains("conflicts with `main` at `tip-sha`"), "{prompt}");
        assert!(prompt.contains(&asks_to_sign("issue-7")), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_comment_prompt_quotes_each_comment_as_written_and_names_the_agents_marker() {
        let comment = ForgeComment {
            id: 1,
            kind: CommentKind::Review,
            target: CommentTarget::PullRequest(12),
            author: "alice".to_owned(),
            author_can_write: true,
            body: "Rename {{branch}}.".to_owned(),
            url: "https://forge.example/acme/app/c/1".to_owned(),
            created_at_epoch_secs: 0,
            location: None,
        };
        let batch = CommentBatch {
            repo: RepoId::parse("acme/app").expect("slug"),
            branch: "fix/typo".to_owned(),
            work: BranchWork::PullRequest(12),
            title: "Fix typo".to_owned(),
            comments: vec![comment],
            fingerprint: Fingerprint::parse("fx-abc123").expect("fingerprint"),
        };
        let signature = signed_by_opus(batch.work.marker());

        let prompt = assemble_comment_handover_prompt(&batch, Path::new("/wt/pr-12"), &signature);

        assert!(prompt.starts_with("# Answer comments on pull request #12 (acme/app)"), "{prompt}");
        assert!(prompt.contains("You are in `/wt/pr-12` on branch `fix/typo`."), "{prompt}");
        assert!(prompt.contains(&asks_to_sign("pr-12")), "{prompt}");
        assert!(prompt.contains("> Rename {{branch}}."), "a comment keeps its own braces: {prompt}");
        assert_eq!(prompt.matches("{{").count(), 1, "{prompt}");
    }
}
