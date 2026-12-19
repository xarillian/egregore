//! Dispatch prompt templates and named section assembly.

use std::path::Path;

use egregore_domain::config::SpecDestination;
use egregore_domain::daemon::CiRepairCandidate;
use egregore_domain::daemon::comment_handover::{AgentMarker, CommentBatch, format_comment_entries};
use egregore_domain::daemon::conflict_handover::ConflictRepair;
use egregore_domain::ports::{IssueId, JobLog, RepoId};

use crate::demiurge::DEMIURGE_REPORT_INSTRUCTION;
use crate::spec_folder::SpecFile;

const DECISIONS_SECTION: &str = include_str!("prompts/decisions_prompt.md").trim_ascii_end();
const DAEMON_KICKOFF_PROMPT_TEMPLATE: &str = include_str!("prompts/daemon_kickoff_prompt.md");
const DAEMON_SPEC_PROMPT_TEMPLATE: &str = include_str!("prompts/daemon_spec_prompt.md");
const CI_REPAIR_PROMPT_TEMPLATE: &str = include_str!("prompts/ci_repair_prompt.md");
const COMMENT_HANDOVER_PROMPT_TEMPLATE: &str = include_str!("prompts/comment_handover_prompt.md");
const CONFLICT_REPAIR_PROMPT_TEMPLATE: &str = include_str!("prompts/conflict_repair_prompt.md");
const KICKOFF_SPEC_SECTION: &str = include_str!("prompts/kickoff_spec_section.md").trim_ascii_end();
const KICKOFF_REVIEW_PASSES_SECTION: &str = include_str!("prompts/kickoff_review_passes_section.md").trim_ascii_end();
const REPORTING_SECTION: &str = include_str!("prompts/reporting_section.md").trim_ascii_end();
const SPEC_LANDING_ISSUE: &str = include_str!("prompts/spec_landing_issue.md").trim_ascii_end();
const SPEC_LANDING_FILE: &str = include_str!("prompts/spec_landing_file.md").trim_ascii_end();
const SPEC_LANDING_BOTH: &str = include_str!("prompts/spec_landing_both.md").trim_ascii_end();

/// Whether a live demiurge terminal is running during this dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DemiurgePresence {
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
    pub demiurge: DemiurgePresence,
    pub review_passes: &'a [String],
    pub spec_destination: &'a SpecDestination,
    pub checkout: &'a Path,
    pub spec_file: Option<&'a SpecFile>,
}

/// Renders the `## Decisions` section with `issue_arg` filled in.
#[must_use]
pub(crate) fn render_decisions_section(issue_arg: &str) -> String {
    DECISIONS_SECTION.replace("{{issue_arg}}", issue_arg)
}

/// Renders the `## Spec` section for a spec file stored on disk.
#[must_use]
pub(crate) fn render_spec_section(path: &Path, spec: &str) -> String {
    KICKOFF_SPEC_SECTION.replace("{{path}}", &path.display().to_string()).replace("{{spec}}", spec)
}

/// Renders the `## Review passes` section for `passes` diffed against `default_branch`.
#[must_use]
pub(crate) fn render_review_passes_section(default_branch: &str, passes: &[String]) -> String {
    let list = passes.iter().map(|p| format!("- `{p}`")).collect::<Vec<_>>().join("\n");
    KICKOFF_REVIEW_PASSES_SECTION.replace("{{default_branch}}", default_branch).replace("{{passes}}", &list)
}

/// Renders the `## Reporting` section telling servitors when to message the demiurge.
#[must_use]
pub(crate) fn render_reporting_section() -> String {
    REPORTING_SECTION.replace("{{report_instruction}}", DEMIURGE_REPORT_INSTRUCTION)
}

/// Renders the sentence telling a spec agent where `egregore spec submit` writes its spec.
#[must_use]
pub(crate) fn render_spec_landing(destination: &SpecDestination, checkout: &Path) -> String {
    let folder = |template: &str, dir: &Path| template.replace("{{folder}}", &checkout.join(dir).display().to_string());
    match destination {
        SpecDestination::Issue => SPEC_LANDING_ISSUE.to_owned(),
        SpecDestination::File { dir } => folder(SPEC_LANDING_FILE, dir),
        SpecDestination::Both { dir } => folder(SPEC_LANDING_BOTH, dir),
    }
}

/// Assembles the implementing agent kickoff prompt from `ctx`.
#[must_use]
pub(crate) fn assemble_kickoff_prompt(ctx: &KickoffContext<'_>) -> String {
    let mut rendered = fill_issue_template(DAEMON_KICKOFF_PROMPT_TEMPLATE, ctx);
    let mut extras = Vec::new();
    if let Some(SpecFile { path, text }) = ctx.spec_file {
        extras.push(render_spec_section(path, text));
    }
    if !ctx.review_passes.is_empty() {
        extras.push(render_review_passes_section(ctx.default_branch, ctx.review_passes));
    }
    if ctx.demiurge == DemiurgePresence::Live {
        extras.push(render_reporting_section());
    }
    insert_before_issue_description(&mut rendered, &extras);
    rendered
}

/// Assembles the spec agent kickoff prompt from `ctx`.
#[must_use]
pub(crate) fn assemble_spec_prompt(ctx: &KickoffContext<'_>) -> String {
    let mut rendered = fill_issue_template(DAEMON_SPEC_PROMPT_TEMPLATE, ctx);
    if ctx.demiurge == DemiurgePresence::Live {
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
    demiurge: DemiurgePresence,
) -> String {
    let mut rendered = CI_REPAIR_PROMPT_TEMPLATE
        .replace("{{decisions}}", &render_decisions_section("<issue>"))
        .replace("{{agent_marker}}", &marker.to_string())
        .replace("{{pr_number}}", &candidate.pr_number.to_string())
        .replace("{{repo}}", &candidate.repo.to_string())
        .replace("{{worktree}}", &worktree.display().to_string())
        .replace("{{branch}}", &candidate.head_ref)
        .replace("{{head_sha}}", &candidate.head_sha)
        .replace("{{workflow_name}}", &candidate.workflow_name)
        .replace("{{run_url}}", &candidate.run_url);
    // Fill logs last so literal `{{...}}` inside build logs stays unexpanded.
    rendered = if logs.is_empty() {
        rendered.replace("{{failed_job_logs}}\n", "")
    } else {
        rendered.replace("{{failed_job_logs}}", &format!("\n{}", render_failed_job_logs(logs)))
    };
    append_demiurge_instruction(&mut rendered, demiurge);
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
    demiurge: DemiurgePresence,
) -> String {
    let mut rendered = CONFLICT_REPAIR_PROMPT_TEMPLATE
        .replace("{{agent_marker}}", &marker.to_string())
        .replace("{{pr_number}}", &conflict.pr_number.to_string())
        .replace("{{repo}}", &conflict.repo.to_string())
        .replace("{{worktree}}", &worktree.display().to_string())
        .replace("{{branch}}", &conflict.head_ref)
        .replace("{{head_sha}}", &conflict.head_sha)
        .replace("{{default_branch}}", &conflict.default_branch)
        .replace("{{default_tip}}", &conflict.default_tip);
    append_demiurge_instruction(&mut rendered, demiurge);
    rendered
}

/// Assembles the comment handover prompt for `batch`, filling untrusted comments last.
#[must_use]
pub(crate) fn assemble_comment_handover_prompt(
    batch: &CommentBatch,
    worktree: &Path,
    demiurge: DemiurgePresence,
) -> String {
    let mut rendered = COMMENT_HANDOVER_PROMPT_TEMPLATE
        .replace("{{target}}", &batch.work.describe())
        .replace("{{repo}}", &batch.repo.to_string())
        .replace("{{worktree}}", &worktree.display().to_string())
        .replace("{{branch}}", &batch.branch)
        .replace("{{agent_marker}}", &batch.work.marker().to_string())
        .replace("{{comments}}", &format_comment_entries(&batch.comments));
    append_demiurge_instruction(&mut rendered, demiurge);
    rendered
}

fn fill_issue_template(template: &str, ctx: &KickoffContext<'_>) -> String {
    let issue_id = ctx.issue_id.to_string();
    let issue_arg = issue_id.trim_start_matches('#');
    // Fill description last so literal `{{...}}` inside an issue description stays unexpanded.
    template
        .replace("{{spec_landing}}", &render_spec_landing(ctx.spec_destination, ctx.checkout))
        .replace("{{decisions}}", &render_decisions_section(issue_arg))
        .replace("{{agent_marker}}", &AgentMarker::for_issue(ctx.issue_id).to_string())
        .replace("{{issue_id}}", &issue_id)
        .replace("{{issue_arg}}", issue_arg)
        .replace("{{repo}}", &ctx.repo.to_string())
        .replace("{{worktree}}", &ctx.worktree.display().to_string())
        .replace("{{branch}}", ctx.branch)
        .replace("{{default_branch}}", ctx.default_branch)
        .replace("{{title}}", ctx.title)
        .replace("{{description}}", ctx.description.trim())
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

fn append_demiurge_instruction(rendered: &mut String, demiurge: DemiurgePresence) {
    if demiurge == DemiurgePresence::Live {
        rendered.push_str("\n\n");
        rendered.push_str(DEMIURGE_REPORT_INSTRUCTION);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_domain::config::SpecDestination;

    use super::{
        render_decisions_section, render_reporting_section, render_review_passes_section, render_spec_landing,
        render_spec_section,
    };

    #[test]
    fn named_dispatch_sections_render_without_unfilled_placeholders() {
        let decisions = render_decisions_section("42");
        assert!(decisions.starts_with("## Decisions"), "{decisions}");
        assert!(decisions.contains("egregore decision ask 42"), "{decisions}");
        assert!(!decisions.contains("{{"), "{decisions}");

        let spec = render_spec_section(Path::new("docs/specs/spec.md"), "1. Step one.");
        assert!(spec.starts_with("## Spec"), "{spec}");
        assert!(spec.contains("`docs/specs/spec.md`"), "{spec}");
        assert!(spec.contains("1. Step one."), "{spec}");
        assert!(!spec.contains("{{"), "{spec}");

        let passes = render_review_passes_section("main", &["/simplify".to_owned(), "/code-review".to_owned()]);
        assert!(passes.starts_with("## Review passes"), "{passes}");
        assert!(passes.contains("`main`"), "{passes}");
        assert!(passes.contains("- `/simplify`\n- `/code-review`"), "{passes}");
        assert!(!passes.contains("{{"), "{passes}");

        let reporting = render_reporting_section();
        assert!(reporting.starts_with("## Reporting"), "{reporting}");
        assert!(reporting.contains("hc send egregore-demiurge"), "{reporting}");
        assert!(!reporting.contains("{{"), "{reporting}");

        for destination in [
            SpecDestination::Issue,
            SpecDestination::File { dir: Path::new("docs/specs").to_path_buf() },
            SpecDestination::Both { dir: Path::new("docs/specs").to_path_buf() },
        ] {
            let landing = render_spec_landing(&destination, Path::new("/repo"));
            assert!(!landing.is_empty());
            assert!(!landing.contains("{{"), "{landing}");
        }
    }
}
