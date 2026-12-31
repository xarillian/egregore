//! `egregore pr open` runs preflight body and advisory lint checks, then opens a pull/merge request. `egregore pr
//! merge-default` merges a default branch that changed guarded files, inside a servitor's sandbox.

use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{PullRequestDraft, RepoId, WorktreeManager as _};
use egregore_factory_workflows::authoring::{PullRequestMarks, create_pr};
use egregore_factory_workflows::change_review::PullRequestReviews;
use egregore_factory_workflows::lint::LintDeps;
use egregore_swarm_runtime::guarded_merge::{MergeOutcome, merge_default};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

use crate::issue_desk::ask_reviews_for_pull_request;
use crate::rpc::agent_socket;
use crate::wiring::{body_rules, build_forge, build_local_git, lint_fallback, lint_judge, manifest_defaults};
use crate::worktree_desk::ask_open_pull_requests;

#[derive(Subcommand)]
pub(crate) enum PrAction {
    /// Run the `preflight` body and advisory lint checks, then open a pull request (a merge request on GitLab).
    Open(OpenArgs),
    /// Merge the default branch into this worktree's branch without writing a guarded file, as the daemon asks a
    /// servitor to do when its pull request conflicts.
    MergeDefault(MergeArgs),
}

#[derive(Args)]
pub(crate) struct MergeArgs {
    /// The default branch's commit to merge, as the daemon named it.
    commit: String,
    /// Worktree to merge into.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
}

#[derive(Args)]
pub(crate) struct OpenArgs {
    /// Repository slug (`owner/repo`).
    repo: String,
    /// Pull request title.
    #[arg(long)]
    title: String,
    /// File containing the pull request body Markdown.
    #[arg(long)]
    body_file: PathBuf,
    /// Head branch name.
    #[arg(long)]
    head: String,
    /// Base branch name (defaults to `default_branch` in `.agents/egregore.toml`).
    #[arg(long)]
    base: Option<String>,
    /// Target repository checkout path.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
}

pub(crate) fn handle_pr(action: PrAction) -> Result<ExitCode> {
    match action {
        PrAction::Open(args) => handle_open(args),
        PrAction::MergeDefault(args) => handle_merge_default(&args),
    }
}

fn handle_merge_default(args: &MergeArgs) -> Result<ExitCode> {
    let config = ProjectConfig::load_from_repo(&args.repo_path)?;
    let outcome = merge_default(&args.repo_path, &config.default_branch, &args.commit)?;
    let code = match outcome {
        MergeOutcome::AlreadyContained | MergeOutcome::Merged => ExitCode::SUCCESS,
        MergeOutcome::Stopped { .. } => ExitCode::FAILURE,
    };
    writeln!(io::stdout().lock(), "{}", describe(&outcome, &args.commit))?;
    Ok(code)
}

/// Says how the merge ended, and what is left to do when it stopped.
fn describe(outcome: &MergeOutcome, commit: &str) -> String {
    let (unmerged, contested, report) = match outcome {
        MergeOutcome::AlreadyContained => return format!("The branch already holds {commit}. Nothing to merge."),
        MergeOutcome::Merged => return format!("Merged {commit} and committed the merge."),
        MergeOutcome::Stopped { unmerged, contested, report } => (unmerged, contested, report),
    };
    if unmerged.is_empty() {
        return format!("git stopped before committing the merge:\n{report}\nFix that, then run `git commit`.");
    }
    let mut lines = vec!["The merge stopped. Resolve these files, then run `git commit`:".to_owned()];
    lines.extend(unmerged.iter().map(|path| format!("  {path}")));
    if contested.is_empty() {
        lines.push("To abort instead, run `git merge --abort`.".to_owned());
        return lines.join("\n");
    }
    lines.push(
        "These are guarded files that both sides changed, so their merged content needs an approval. Write each whole \
         merged file outside the worktree, run this for them, and end your turn:"
            .to_owned(),
    );
    let files: Vec<String> = contested.iter().map(|path| format!("--file {path} <new file> <reason>")).collect();
    let add = format!("git add {}", contested.join(" "));
    lines.push(format!("  egregore divine approval {}", files.join(" ")));
    lines.push(format!("After the approval, run `{add}`."));
    lines.push(format!("To abort instead, run `{add}` and then `git merge --abort`."));
    lines.join("\n")
}

fn handle_open(args: OpenArgs) -> Result<ExitCode> {
    let repo_id = RepoId::parse(&args.repo)?;
    let config = ProjectConfig::load_layered(&args.repo_path, &manifest_defaults(None)?)?;
    let asked =
        agent_socket().map(|socket| ask_open_pull_requests(&socket, &args.repo, &args.head)).transpose()?.flatten();
    if let Some(archon) = &asked {
        archon.require_room()?;
    }
    let reviews = ended_reviews(&args.repo, &config)?;
    let forge = build_forge(&repo_id, &config)?;
    let body = fs::read_to_string(&args.body_file)?;
    let base_branch = args.base.unwrap_or_else(|| config.default_branch.clone());
    let git = build_local_git(config.forge.kind, None);
    let connect = lint_judge(None, None);
    let fallback = lint_fallback(None, None);
    let fingerprint = LocalWorktreeManager.read_fingerprint(&args.repo_path)?;
    let rules = body_rules(&args.repo_path, config.forge.kind)?;
    let opened = create_pr(
        forge.as_ref(),
        &args.repo_path,
        &config,
        &PullRequestDraft { title: args.title, body, head_branch: args.head, base_branch },
        &LintDeps { git: &git, connect: &connect, fallback: &fallback },
        PullRequestMarks {
            fingerprint: fingerprint.as_ref(),
            archon: asked.as_ref().map(|asked| asked.archon.as_str()),
            adversarial_review: reviews.as_deref(),
        },
        &rules,
    )?;
    let mut out = io::stdout().lock();
    if let Some(notice) = opened.notice {
        writeln!(out, "{notice}")?;
    }
    writeln!(out, "Opened PR #{}: {}", opened.pull_request.number, opened.pull_request.url)?;
    Ok(ExitCode::SUCCESS)
}

/// Returns the section that a pull request in `repo` gets on the reviews of this agent's change. Outside an agent there are
/// none.
///
/// # Errors
///
/// Returns [`Error::Validation`] while the reviews are open or a finding has no answer, and [`Error::Config`] when the project
/// has reviews and no daemon answers.
fn ended_reviews(repo: &str, config: &ProjectConfig) -> Result<Option<String>> {
    let Some(socket) = agent_socket() else { return Ok(None) };
    match ask_reviews_for_pull_request(&socket, repo)? {
        Some(PullRequestReviews { missing: Some(missing), .. }) => {
            Err(Error::Validation(format!("the pull request cannot open yet: {missing}")))
        }
        Some(PullRequestReviews { missing: None, section }) => Ok(section),
        None if config.adversarial_review.enabled => Err(Error::Config(format!(
            "no daemon answers at {}, so egregore cannot tell whether the reviews of this change have ended. Run the \
             command again later",
            socket.display()
        ))),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use egregore_swarm_runtime::guarded_merge::MergeOutcome;

    use super::describe;

    fn stopped(unmerged: &[&str], contested: &[&str]) -> MergeOutcome {
        let owned = |paths: &[&str]| paths.iter().map(|path| (*path).to_owned()).collect();
        let report = "hook refused".to_owned();
        MergeOutcome::Stopped { unmerged: owned(unmerged), contested: owned(contested), report }
    }

    #[test]
    fn a_stop_on_guarded_files_says_how_to_get_them_approved_and_how_to_abort() {
        // Setup
        let outcome = stopped(&["src/lib.rs", ".agents/egregore.toml"], &[".agents/egregore.toml"]);

        // Execute
        let text = describe(&outcome, "abc");

        // Assert
        for line in [
            "  src/lib.rs",
            "egregore divine approval --file .agents/egregore.toml <new file> <reason>",
            "After the approval, run `git add .agents/egregore.toml`.",
            "run `git add .agents/egregore.toml` and then `git merge --abort`",
        ] {
            assert!(text.contains(line), "{line}: {text}");
        }
    }

    #[test]
    fn a_stop_on_other_files_asks_for_no_approval() {
        // Setup
        let outcome = stopped(&["src/lib.rs"], &[]);

        // Execute
        let text = describe(&outcome, "abc");

        // Assert
        assert!(text.contains("  src/lib.rs") && text.contains("run `git merge --abort`"), "{text}");
        assert!(!text.contains("approval"), "{text}");
    }

    #[test]
    fn a_stop_with_nothing_unmerged_shows_what_git_printed() {
        // Setup
        let outcome = stopped(&[], &[]);

        // Execute
        let text = describe(&outcome, "abc");

        // Assert
        assert!(text.contains("hook refused") && text.contains("run `git commit`"), "{text}");
    }
}
