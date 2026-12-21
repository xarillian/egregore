//! Dispatch prompt templates and named section assembly.

use std::path::Path;

use egregore_factory_rules::daemon::CiRepairCandidate;
use egregore_factory_rules::daemon::comment_handover::{AgentMarker, CommentBatch, format_comment_entries};
use egregore_factory_rules::daemon::conflict_handover::ConflictRepair;
use egregore_factory_rules::ports::{IssueId, JobLog, RepoId};
use egregore_factory_rules::template::fill;

use crate::aeon::AEON_REPORT_INSTRUCTION;

const DECISIONS_SECTION: &str = include_str!("prompts/decisions_prompt.md").trim_ascii_end();
const DAEMON_KICKOFF_PROMPT_TEMPLATE: &str = include_str!("prompts/daemon_kickoff_prompt.md");
const DAEMON_SPEC_PROMPT_TEMPLATE: &str = include_str!("prompts/daemon_spec_prompt.md");
const CI_REPAIR_PROMPT_TEMPLATE: &str = include_str!("prompts/ci_repair_prompt.md");
const COMMENT_HANDOVER_PROMPT_TEMPLATE: &str = include_str!("prompts/comment_handover_prompt.md");
const CONFLICT_REPAIR_PROMPT_TEMPLATE: &str = include_str!("prompts/conflict_repair_prompt.md");
const KICKOFF_SPEC_SECTION: &str = include_str!("prompts/kickoff_spec_section.md").trim_ascii_end();
const KICKOFF_REVIEW_PASSES_SECTION: &str = include_str!("prompts/kickoff_review_passes_section.md").trim_ascii_end();
const REPORTING_SECTION: &str = include_str!("prompts/reporting_section.md").trim_ascii_end();
/// Tells a spec agent where `egregore spec submit` stores its spec.
const SPEC_LANDING: &str = include_str!("prompts/spec_landing.md").trim_ascii_end();

/// Whether a live aeon terminal is running during this dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AeonPresence {
    Live,
    Absent,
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
    pub aeon: AeonPresence,
    pub review_passes: &'a [String],
    pub spec_ref: Option<(&'a str, &'a str)>,
}

/// Renders the `## Decisions` section with `issue_arg` filled in.
#[must_use]
pub(crate) fn render_decisions_section(issue_arg: &str) -> String {
    fill(DECISIONS_SECTION, &[("issue_arg", issue_arg)])
}

/// Renders the `## Spec` section for a spec stored in `egregore.db`.
#[must_use]
pub(crate) fn render_spec_section(spec_ref: &str, spec: &str) -> String {
    fill(KICKOFF_SPEC_SECTION, &[("spec_ref", spec_ref), ("spec", spec)])
}

/// Renders the `## Review passes` section for `passes` diffed against `default_branch`.
#[must_use]
pub(crate) fn render_review_passes_section(default_branch: &str, passes: &[String]) -> String {
    let list = passes.iter().map(|p| format!("- `{p}`")).collect::<Vec<_>>().join("\n");
    fill(KICKOFF_REVIEW_PASSES_SECTION, &[("default_branch", default_branch), ("passes", &list)])
}

/// Renders the `## Reporting` section telling servitors when to message the aeon.
#[must_use]
pub(crate) fn render_reporting_section() -> String {
    fill(REPORTING_SECTION, &[("report_instruction", AEON_REPORT_INSTRUCTION)])
}

/// Assembles the implementing agent kickoff prompt from `ctx`.
#[must_use]
pub(crate) fn assemble_kickoff_prompt(ctx: &KickoffContext<'_>) -> String {
    let mut rendered = fill_issue_template(DAEMON_KICKOFF_PROMPT_TEMPLATE, ctx);
    let mut extras = Vec::new();
    if let Some((spec_ref, text)) = ctx.spec_ref {
        extras.push(render_spec_section(spec_ref, text));
    }
    if !ctx.review_passes.is_empty() {
        extras.push(render_review_passes_section(ctx.default_branch, ctx.review_passes));
    }
    if ctx.aeon == AeonPresence::Live {
        extras.push(render_reporting_section());
    }
    insert_before_issue_description(&mut rendered, &extras);
    rendered
}

/// Assembles the spec agent kickoff prompt from `ctx`.
#[must_use]
pub(crate) fn assemble_spec_prompt(ctx: &KickoffContext<'_>) -> String {
    let mut rendered = fill_issue_template(DAEMON_SPEC_PROMPT_TEMPLATE, ctx);
    if ctx.aeon == AeonPresence::Live {
        insert_before_issue_description(&mut rendered, &[render_reporting_section()]);
    }
    rendered
}

/// Assembles the CI repair prompt for `candidate`, including cleaned tails for any `logs`.
#[must_use]
pub(crate) fn assemble_ci_repair_prompt(
    candidate: &CiRepairCandidate,
    worktree: &Path,
    marker: &AgentMarker,
    logs: &[JobLog],
    aeon: AeonPresence,
) -> String {
    let failed_job_logs = if logs.is_empty() { String::new() } else { format!("\n\n{}", render_failed_job_logs(logs)) };
    let mut rendered = fill(
        CI_REPAIR_PROMPT_TEMPLATE,
        &[
            ("decisions", &render_decisions_section("<issue>")),
            ("agent_marker", &marker.to_string()),
            ("pr_number", &candidate.pr_number.to_string()),
            ("repo", &candidate.repo.to_string()),
            ("worktree", &worktree.display().to_string()),
            ("branch", &candidate.head_ref),
            ("head_sha", &candidate.head_sha),
            ("workflow_name", &candidate.workflow_name),
            ("run_url", &candidate.run_url),
            ("failed_job_logs", &failed_job_logs),
        ],
    );
    append_aeon_instruction(&mut rendered, aeon);
    rendered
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

fn fence_for(text: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            run = run.saturating_add(1);
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(longest.saturating_add(1).max(3))
}

/// Assembles the conflict resolution prompt for `conflict`.
#[must_use]
pub(crate) fn assemble_conflict_repair_prompt(
    conflict: &ConflictRepair,
    worktree: &Path,
    marker: &AgentMarker,
    aeon: AeonPresence,
) -> String {
    let mut rendered = fill(
        CONFLICT_REPAIR_PROMPT_TEMPLATE,
        &[
            ("agent_marker", &marker.to_string()),
            ("pr_number", &conflict.pr_number.to_string()),
            ("repo", &conflict.repo.to_string()),
            ("worktree", &worktree.display().to_string()),
            ("branch", &conflict.head_ref),
            ("head_sha", &conflict.head_sha),
            ("default_branch", &conflict.default_branch),
            ("default_tip", &conflict.default_tip),
        ],
    );
    append_aeon_instruction(&mut rendered, aeon);
    rendered
}

/// Assembles the comment handover prompt for `batch`.
#[must_use]
pub(crate) fn assemble_comment_handover_prompt(batch: &CommentBatch, worktree: &Path, aeon: AeonPresence) -> String {
    let mut rendered = fill(
        COMMENT_HANDOVER_PROMPT_TEMPLATE,
        &[
            ("target", &batch.work.describe()),
            ("repo", &batch.repo.to_string()),
            ("worktree", &worktree.display().to_string()),
            ("branch", &batch.branch),
            ("agent_marker", &batch.work.marker().to_string()),
            ("comments", &format_comment_entries(&batch.comments)),
        ],
    );
    append_aeon_instruction(&mut rendered, aeon);
    rendered
}

fn fill_issue_template(template: &str, ctx: &KickoffContext<'_>) -> String {
    let issue_id = ctx.issue_id.to_string();
    let issue_arg = issue_id.trim_start_matches('#');
    fill(
        template,
        &[
            ("spec_landing", SPEC_LANDING),
            ("decisions", &render_decisions_section(issue_arg)),
            ("agent_marker", &AgentMarker::for_issue(ctx.issue_id).to_string()),
            ("issue_id", &issue_id),
            ("issue_arg", issue_arg),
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

fn append_aeon_instruction(rendered: &mut String, aeon: AeonPresence) {
    if aeon == AeonPresence::Live {
        rendered.push_str("\n\n");
        rendered.push_str(AEON_REPORT_INSTRUCTION);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_factory_rules::daemon::comment_handover::{AgentMarker, BranchWork, CommentBatch};
    use egregore_factory_rules::daemon::conflict_handover::ConflictRepair;
    use egregore_factory_rules::fingerprint::Fingerprint;
    use egregore_factory_rules::ports::{CommentKind, CommentTarget, ForgeComment, IssueId, RepoId};

    use super::{
        AeonPresence, KickoffContext, SPEC_LANDING, assemble_comment_handover_prompt, assemble_conflict_repair_prompt,
        assemble_kickoff_prompt, assemble_spec_prompt, render_decisions_section, render_reporting_section,
        render_review_passes_section, render_spec_section,
    };

    /// Issue #12 of `acme/factory`, titled "Add a flag".
    struct Issue {
        repo: RepoId,
        id: IssueId,
    }

    fn issue() -> Issue {
        Issue { repo: RepoId::parse("acme/factory").expect("slug"), id: IssueId::GitHub(12) }
    }

    impl Issue {
        /// Returns the kickoff of this issue in a worktree off `trunk`, with no aeon, review passes, or spec.
        fn kickoff<'a>(&'a self, description: &'a str) -> KickoffContext<'a> {
            KickoffContext {
                repo: &self.repo,
                issue_id: &self.id,
                title: "Add a flag",
                description,
                worktree: Path::new("/work/acme-12"),
                branch: "egregore/12-flag",
                default_branch: "trunk",
                aeon: AeonPresence::Absent,
                review_passes: &[],
                spec_ref: None,
            }
        }
    }

    #[test]
    fn named_dispatch_sections_render_without_unfilled_placeholders() {
        // Execute
        let decisions = render_decisions_section("42");
        let spec = render_spec_section("spec-1 rev 1", "1. Step one.");
        let passes = render_review_passes_section("main", &["/simplify".to_owned(), "/code-review".to_owned()]);
        let reporting = render_reporting_section();

        // Assert
        assert!(decisions.starts_with("## Decisions"), "{decisions}");
        assert!(decisions.contains("egregore board post --parent-ref 42"), "{decisions}");
        assert!(!decisions.contains("{{"), "{decisions}");

        assert!(spec.starts_with("## Spec"), "{spec}");
        assert!(spec.contains("`spec-1 rev 1`"), "{spec}");
        assert!(spec.contains("1. Step one."), "{spec}");
        assert!(!spec.contains("{{"), "{spec}");

        assert!(passes.starts_with("## Review passes"), "{passes}");
        assert!(passes.contains("`main`"), "{passes}");
        assert!(passes.contains("- `/simplify`\n- `/code-review`"), "{passes}");
        assert!(!passes.contains("{{"), "{passes}");

        assert!(reporting.starts_with("## Reporting"), "{reporting}");
        assert!(reporting.contains("Mention `@aeon`"), "{reporting}");
        assert!(!reporting.contains("{{"), "{reporting}");

        assert!(SPEC_LANDING.contains("egregore.db"), "{SPEC_LANDING}");
        assert!(SPEC_LANDING.contains("spec_draft"), "{SPEC_LANDING}");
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
        assert!(prompt.contains("review triage in CI judges them"), "{prompt}");
        assert!(!prompt.contains("until every lint passes"), "{prompt}");
        assert!(
            prompt.contains("End every comment you post on the git forge with `<!-- egregore:agent issue-12 -->`."),
            "{prompt}"
        );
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
        assert!(prompt.contains("A criterion that holds only in part is not met."), "{prompt}");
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
        assert!(prompt.contains("The issue's acceptance criteria remain the source of truth for done."), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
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
        let ask = prompt.find("To ask a blocking question, run `egregore board post").expect("ask syntax");
        assert!(decide < ask, "deciding comes before asking: {prompt}");
        assert!(prompt.contains("Decisions are local to this issue and do not carry over across issues."), "{prompt}");
        assert!(prompt.contains("rather than recording them in the ledger"), "{prompt}");
        assert!(prompt.contains("note non-obvious ones in the pull request description"), "{prompt}");
        assert!(prompt.contains("genuine product or behavioral ambiguity"), "{prompt}");
        assert!(prompt.contains("would be surprised by what the software does"), "{prompt}");
        assert!(prompt.contains("so review triage holds it for the maintainer"), "{prompt}");
        assert!(prompt.contains("Keep working on unrelated parts while waiting."), "{prompt}");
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
    fn kickoff_and_spec_prompts_carry_report_line_only_when_aeon_is_live_and_include_review_passes() {
        let issue = issue();
        let passes = ["/simplify".to_owned(), "/code-review xhigh".to_owned()];
        let live = KickoffContext { aeon: AeonPresence::Live, review_passes: &passes, ..issue.kickoff("Add flag.") };
        let quiet = issue.kickoff("Add flag.");

        let (impl_live, spec_live) = (assemble_kickoff_prompt(&live), assemble_spec_prompt(&live));
        let (impl_quiet, spec_quiet) = (assemble_kickoff_prompt(&quiet), assemble_spec_prompt(&quiet));

        assert!(impl_live.contains("Mention `@aeon`"), "{impl_live}");
        assert!(impl_live.contains("## Review passes"), "{impl_live}");
        assert!(spec_live.contains("Mention `@aeon`"), "{spec_live}");
        assert!(!impl_quiet.contains("Mention `@aeon`"), "{impl_quiet}");
        assert!(!impl_quiet.contains("## Review passes"), "{impl_quiet}");
        assert!(!spec_quiet.contains("Mention `@aeon`"), "{spec_quiet}");
    }

    #[test]
    fn the_implementing_agent_runs_review_passes_before_it_opens_the_pull_request() {
        let issue = issue();
        let passes = ["/simplify".to_owned(), "/code-review xhigh".to_owned()];
        let kickoff = KickoffContext { review_passes: &passes, ..issue.kickoff("Add flag.") };

        let prompt = assemble_kickoff_prompt(&kickoff);

        let lead_in =
            prompt.find("Before you open the pull request, run these review passes in order").expect("lead-in");
        let simplify = prompt.find("- `/simplify`").expect("simplify pass");
        let code_review = prompt.find("- `/code-review xhigh`").expect("code-review pass");
        let reopen = prompt.find("then open the pull request.").expect("open after passes");
        assert!(lead_in < simplify && simplify < code_review && code_review < reopen, "{prompt}");
        assert!(prompt.contains("the whole change your branch makes against `trunk`"), "{prompt}");
        assert!(prompt.contains("and fix what each one finds"), "{prompt}");
        assert!(!prompt.contains("Once the pull request is open and CI is green"), "{prompt}");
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
        let conflict = ConflictRepair {
            repo: RepoId::parse("acme/app").expect("slug"),
            pr_number: 7,
            title: "Fix 7".to_owned(),
            head_sha: "sha-7".to_owned(),
            head_ref: "egregore/issue-7".to_owned(),
            default_branch: "main".to_owned(),
            default_tip: "tip-sha".to_owned(),
            attempt: 1,
            fingerprint: Fingerprint::parse("fx-abc123").expect("fingerprint"),
        };
        let marker = AgentMarker::for_issue(&IssueId::GitHub(7));

        let prompt =
            assemble_conflict_repair_prompt(&conflict, Path::new("/wt/issue-7"), &marker, AeonPresence::Absent);

        assert!(prompt.starts_with("# Resolve Conflicts on PR #7 (acme/app)"), "{prompt}");
        assert!(prompt.contains("You are in `/wt/issue-7` on branch `egregore/issue-7` (`sha-7`)."), "{prompt}");
        assert!(prompt.contains("conflicts with `main` at `tip-sha`"), "{prompt}");
        assert!(prompt.contains("End every comment you post on the git forge with `<!-- egregore:agent issue-7 -->`."));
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

        let prompt = assemble_comment_handover_prompt(&batch, Path::new("/wt/pr-12"), AeonPresence::Absent);

        assert!(prompt.starts_with("# Answer comments on pull request #12 (acme/app)"), "{prompt}");
        assert!(prompt.contains("You are in `/wt/pr-12` on branch `fix/typo`."), "{prompt}");
        assert!(prompt.contains("`<!-- egregore:agent pr-12 -->`"), "{prompt}");
        assert!(prompt.contains("> Rename {{branch}}."), "a comment keeps its own braces: {prompt}");
        assert_eq!(prompt.matches("{{").count(), 1, "{prompt}");
    }
}
