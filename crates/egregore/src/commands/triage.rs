//! `egregore triage`: `issue`, `review`, and `lints`.

use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::iter;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};

use egregore_factory_rules::config::{ProjectConfig, ReviewConfig};
use egregore_factory_rules::daemon_log::{DaemonLog, LedgerLog, StructuredDaemonLog};
use egregore_factory_rules::decision::DecisionChoice;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::model_attribution::ModelAttribution;
use egregore_factory_rules::ports::{ClassifierBackend, CodeForge, IssueId, IssueTracker, LedgerStore, RepoId};
use egregore_factory_rules::triage::review_rules::CheckConclusion;
use egregore_factory_rules::triage::summary::{
    ALLOWED_BY_MARKER, ALLOWED_BY_SETTING, SIZE_LIMIT_OFF, attribution_note,
};
use egregore_factory_workflows::triage::issue::{IssueTriageOutcome, TriagedProject, run_logged_issue_triage};
use egregore_factory_workflows::triage::lints::{LintTriageDeps, run_lint_triage};
use egregore_factory_workflows::triage::operator_questions::TriageStores;
use egregore_factory_workflows::triage::review::{
    CommitSource, ReviewDecision, ReviewDeps, ReviewOutcome, ReviewTriageInput, ReviewVerdict, WorkingTreeDecision,
    WorkingTreeDeps, WorkingTreeReview, decide_review, review_working_tree, run_review_triage,
};
use egregore_swarm_runtime::daemon_log::{self, StructuredLogWriter};
use egregore_swarm_runtime::git::{LocalGit, LocalRuleRunner, current_branch};

use crate::divining_adapter::DiviningSpecStore;
use crate::wiring::{
    build_classifier, build_forge, build_local_git, build_tracker, could_not_run, existing_database, lint_judge,
    manifest_defaults, now_epoch_secs, open_optional_ledger, triage_decision,
};

#[derive(Subcommand)]
pub(crate) enum TriageTarget {
    /// Evaluate an issue (`42` on GitHub or GitLab, `ENG-42` on Linear) against fixed rules and classifiers.
    Issue {
        /// Repository slug (`owner/repo`).
        repo: String,
        /// Issue number (`42`) or Linear identifier (`ENG-42`).
        issue_id: String,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
        /// Path to the SQLite ledger and board (defaults to this machine's `egregore.db` when there is one). Without
        /// it, triage records no verdict and cannot ask the operator.
        #[arg(long)]
        ledger: Option<PathBuf>,
        /// Decision model to classify with (`jev` or a name under `[decision.models]` in the machine config).
        #[arg(long)]
        decision_model: Option<String>,
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that declares local decision
        /// models.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Evaluate a pull request (a merge request on GitLab) against maintainer sign-off, fixed rules, and review
    /// classifiers.
    Review(ReviewArgs),
    /// Judge a pull request against the decision-model lints and post the `Lints` commit status.
    Lints(PullRequestEventArgs),
}

/// The pull request a CI event triggered triage for, and where to read the project.
#[derive(Args)]
pub(crate) struct PullRequestEventArgs {
    /// Repository slug (`owner/repo`).
    repo: String,
    /// Pull request number (the merge request IID on GitLab).
    #[arg(long)]
    pr: Option<u64>,
    /// Head commit SHA (used by `workflow_run` triggers).
    #[arg(long)]
    head_sha: Option<String>,
    /// Name of the CI event that triggered triage (`workflow_run` finds the pull request from `--head-sha`).
    #[arg(long, default_value = "workflow_dispatch")]
    event: String,
    /// URL of the CI run the commit status links to for details.
    #[arg(long, default_value = "")]
    run_url: String,
    /// Maintainer's forge username (defaults to the repository owner).
    #[arg(long)]
    maintainer: Option<String>,
    /// Target repository checkout path.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
}

#[derive(Args)]
pub(crate) struct ReviewArgs {
    #[command(flatten)]
    triggered: PullRequestEventArgs,
    /// Path to the SQLite ledger (triage records no verdict without it).
    #[arg(long, conflicts_with = "dry_run")]
    ledger: Option<PathBuf>,
    /// Decision model to classify with (`jev` or a name under `[decision.models]` in the machine config).
    #[arg(long)]
    decision_model: Option<String>,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that declares local decision models.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Print the verdict instead of publishing it, and exit 0 when the change may merge on its own, 1 when it is held,
    /// or 2 when triage cannot run. Without `--pr` or `--head-sha`, reviews the working tree's change.
    #[arg(long)]
    dry_run: bool,
    /// Ref the working tree's change branches from (defaults to the manifest's `default_branch`).
    #[arg(long, requires = "dry_run", conflicts_with_all = ["pr", "head_sha"])]
    base: Option<String>,
    /// Issue the working tree's change implements (defaults to the issue its branch or `--description` names).
    #[arg(long, requires = "dry_run", conflicts_with_all = ["pr", "head_sha"])]
    issue: Option<String>,
    /// File holding the pull request description to review the working tree's change with.
    #[arg(long, requires = "dry_run", conflicts_with_all = ["pr", "head_sha"])]
    description: Option<PathBuf>,
}

impl ReviewArgs {
    const fn reviews_working_tree(&self) -> bool {
        self.triggered.pr.is_none() && self.triggered.head_sha.is_none()
    }
}

pub(crate) fn handle_triage(target: TriageTarget) -> Result<ExitCode> {
    match target {
        TriageTarget::Issue { repo, issue_id, repo_path, ledger, decision_model, config: machine_config } => {
            let repo_id = RepoId::parse(&repo)?;
            let config = ProjectConfig::load_layered(&repo_path, &manifest_defaults(machine_config.as_deref())?)?;
            let parsed_id = IssueId::parse_for_tracker(&issue_id, config.tracker.kind)?;
            let choice = triage_decision(decision_model.as_deref(), machine_config.as_deref(), &config)?;
            let classifier = build_classifier(&choice)?;
            let tracker = build_tracker(&repo_id, &config, ledger.as_deref())?;
            let database = existing_database(ledger)?;
            let opened = match database.as_deref() {
                Some(path) => open_optional_ledger(Some(path))?.zip(Some(DiviningSpecStore::open(path)?)),
                None => None,
            };
            let stores =
                opened.as_ref().map(|(ledger, board)| TriageStores { ledger, board, now_epoch_secs: now_epoch_secs() });

            let writer = StructuredLogWriter::new(io::stderr(), daemon_log::default_path()?)?;
            let file_log = StructuredDaemonLog::new(&writer);
            // CI triages without a ledger, and its log is the job's output.
            let ledger_log = opened.as_ref().map(|(ledger, _)| LedgerLog::new(ledger, &file_log, now_epoch_secs()));
            let log: &dyn DaemonLog = match &ledger_log {
                Some(log) => log,
                None => &file_log,
            };
            let outcome = run_logged_issue_triage(
                log,
                tracker.as_ref(),
                classifier.as_deref(),
                &repo_id,
                &parsed_id,
                TriagedProject { config: &config, path: &repo_path },
                stores,
            )?;
            let mut out = io::stdout().lock();
            let (verdict, reasons) = match outcome {
                IssueTriageOutcome::Ready => {
                    writeln!(out, "{repo_id} {parsed_id} is ready for implementation.")?;
                    return Ok(ExitCode::SUCCESS);
                }
                IssueTriageOutcome::NotReady(reasons) => ("is not ready:".to_owned(), reasons),
                IssueTriageOutcome::Asked { thread, reasons } => {
                    (format!("waits for the operator's answer in {thread} on the board."), reasons)
                }
                IssueTriageOutcome::OutsideTriageStage(description) => {
                    writeln!(out, "{repo_id} {parsed_id} was not judged: it {description}.")?;
                    return Ok(ExitCode::FAILURE);
                }
            };
            writeln!(out, "{repo_id} {parsed_id} {verdict}")?;
            for reason in reasons {
                writeln!(out, "- {reason}")?;
            }
            Ok(ExitCode::from(3))
        }
        TriageTarget::Review(args) => handle_review(&args),
        TriageTarget::Lints(args) => publish_lints(&args),
    }
}

/// Reads the manifest without `[defaults]`, as CI has no machine config.
fn publish_lints(args: &PullRequestEventArgs) -> Result<ExitCode> {
    let config = ProjectConfig::load_from_repo(&args.repo_path)?;
    let repo_id = RepoId::parse(&args.repo)?;
    let forge = build_forge(&repo_id, &config)?;
    let git = build_local_git(config.forge.kind, None);
    let connect = lint_judge(None, None);
    let deps = LintTriageDeps { forge: forge.as_ref(), git: &git, connect: &connect };
    let outcome = run_lint_triage(&deps, &args.input(&repo_id, &config))?;
    writeln!(io::stdout().lock(), "{outcome}")?;
    Ok(ExitCode::SUCCESS)
}

impl PullRequestEventArgs {
    fn input(&self, repo_id: &RepoId, config: &ProjectConfig) -> ReviewTriageInput {
        ReviewTriageInput {
            pr_number: self.pr,
            head_sha: self.head_sha.clone(),
            event_name: self.event.clone(),
            run_url: self.run_url.clone(),
            step_summary: env::var_os("GITHUB_STEP_SUMMARY").filter(|path| !path.is_empty()).map(PathBuf::from),
            repo_path: self.repo_path.clone(),
            maintainer: self
                .maintainer
                .clone()
                .unwrap_or_else(|| config.tracker.effective_maintainer(repo_id).to_owned()),
            commit_source: CommitSource::FetchOrigin,
        }
    }
}

fn handle_review(args: &ReviewArgs) -> Result<ExitCode> {
    if !args.dry_run {
        return publish_review(args);
    }
    Ok(match dry_run(args) {
        Ok(code) => code,
        Err(err) => could_not_run(&err),
    })
}

fn publish_review(args: &ReviewArgs) -> Result<ExitCode> {
    let (config, choice) = load_project(args)?;
    let ports = ReviewPorts::connect(args, &config, &choice)?;
    let ledger = open_optional_ledger(args.ledger.as_deref())?;
    let deps = ports.deps(ledger.as_ref().map(|l| -> &dyn LedgerStore { l }));
    match run_review_triage(&deps, &args.triggered.input(&ports.repo_id, &config))? {
        ReviewOutcome::Concluded(conclusion) => {
            writeln!(io::stdout().lock(), "Review triage concluded: {}", conclusion.as_str())?;
            Ok(ExitCode::SUCCESS)
        }
        ReviewOutcome::Stale { head_sha } => skip_stale(&head_sha),
    }
}

fn dry_run(args: &ReviewArgs) -> Result<ExitCode> {
    let (config, choice) = load_project(args)?;
    if args.reviews_working_tree() {
        return dry_run_working_tree(args, &config, &choice);
    }
    let ports = ReviewPorts::connect(args, &config, &choice)?;
    match decide_review(&ports.deps(None), &args.triggered.input(&ports.repo_id, &config), &config)? {
        ReviewDecision::Stale { head_sha } => skip_stale(&head_sha),
        ReviewDecision::Decided { verdict, allowed_attribution, .. } => print_verdict(
            "Dry run: nothing was published to the pull request or the ledger.",
            &verdict,
            &config.review,
            &attribution_note(ALLOWED_BY_MARKER, &allowed_attribution),
        ),
        ReviewDecision::Unclassified { failure, .. } => Err(failure),
    }
}

fn skip_stale(head_sha: &str) -> Result<ExitCode> {
    writeln!(
        io::stdout().lock(),
        "Review triage skipped: commit {head_sha} is no longer the head of an open pull request"
    )?;
    Ok(ExitCode::SUCCESS)
}

fn dry_run_working_tree(args: &ReviewArgs, config: &ProjectConfig, choice: &DecisionChoice) -> Result<ExitCode> {
    let classifier = build_classifier(choice)?;
    let repo_id = RepoId::parse(&args.triggered.repo)?;
    let connect_tracker = || build_tracker(&repo_id, config, args.ledger.as_deref());
    let issue = args.issue.as_deref().map(|raw| IssueId::parse_for_tracker(raw, config.tracker.kind)).transpose()?;
    let description = args.description.as_deref().map(fs::read_to_string).transpose()?.unwrap_or_default();
    let head_ref = current_branch(&args.triggered.repo_path)?;
    let git = build_local_git(config.forge.kind, args.config.as_deref());
    let deps = WorkingTreeDeps {
        tracker: &connect_tracker,
        classifier: classifier.as_deref(),
        git: &git,
        rules: &LocalRuleRunner,
    };
    let review = WorkingTreeReview {
        repo_path: &args.triggered.repo_path,
        base: args.base.as_deref(),
        issue,
        head_ref: &head_ref,
        description: &description,
        attribution: ModelAttribution::from_env(),
    };
    let WorkingTreeDecision { verdict, allowed_attribution } = review_working_tree(&deps, config, &review)?;
    print_verdict(
        "Dry run on the working tree: maintainer sign-off, CI, and the external-contributor label need a pull request, \
         so they were skipped, and the classifiers saw no pull request title.",
        &verdict,
        &config.review,
        &attribution_note(ALLOWED_BY_SETTING, &allowed_attribution),
    )
}

/// Reads the manifest without `[defaults]`, so a dry run reaches the verdict CI reaches.
fn load_project(args: &ReviewArgs) -> Result<(ProjectConfig, DecisionChoice)> {
    let config = ProjectConfig::load_from_repo(&args.triggered.repo_path)?;
    let choice = triage_decision(args.decision_model.as_deref(), args.config.as_deref(), &config)?;
    Ok((config, choice))
}

fn print_verdict(
    preamble: &str,
    verdict: &ReviewVerdict,
    review: &ReviewConfig,
    attribution_note: &[String],
) -> Result<ExitCode> {
    let mut out = io::stdout().lock();
    for line in report_lines(preamble, verdict, review, attribution_note) {
        writeln!(out, "{line}")?;
    }
    Ok(match verdict.conclusion() {
        CheckConclusion::Success => ExitCode::SUCCESS,
        CheckConclusion::ActionRequired => ExitCode::FAILURE,
    })
}

fn report_lines(
    preamble: &str,
    verdict: &ReviewVerdict,
    review: &ReviewConfig,
    attribution_note: &[String],
) -> Vec<String> {
    let size_note = review.max_diff_lines.is_none().then(|| SIZE_LIMIT_OFF.to_owned());
    iter::once(preamble.to_owned()).chain(size_note).chain(attribution_note.to_vec()).chain(verdict.lines()).collect()
}

struct ReviewPorts {
    repo_id: RepoId,
    forge: Box<dyn CodeForge>,
    tracker: Box<dyn IssueTracker>,
    classifier: Result<Option<Box<dyn ClassifierBackend>>>,
    git: LocalGit,
}

impl ReviewPorts {
    fn connect(args: &ReviewArgs, config: &ProjectConfig, choice: &DecisionChoice) -> Result<Self> {
        let repo_id = RepoId::parse(&args.triggered.repo)?;
        Ok(Self {
            forge: build_forge(&repo_id, config)?,
            tracker: build_tracker(&repo_id, config, args.ledger.as_deref())?,
            classifier: build_classifier(choice),
            git: build_local_git(config.forge.kind, args.config.as_deref()),
            repo_id,
        })
    }

    fn deps<'a>(&'a self, ledger: Option<&'a dyn LedgerStore>) -> ReviewDeps<'a> {
        ReviewDeps {
            forge: self.forge.as_ref(),
            tracker: self.tracker.as_ref(),
            classifier: self.classifier.as_ref().map(Option::as_deref),
            git: &self.git,
            rules: &LocalRuleRunner,
            ledger,
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use egregore_factory_rules::config::ReviewConfig;
    use egregore_factory_rules::triage::summary::SIZE_LIMIT_OFF;
    use egregore_factory_workflows::triage::review::ReviewVerdict;

    use super::{ReviewArgs, report_lines};

    #[derive(Parser)]
    struct Review {
        #[command(flatten)]
        args: ReviewArgs,
    }

    fn parse(flags: &[&str]) -> Result<ReviewArgs, clap::Error> {
        Review::try_parse_from(["review", "owner/repo"].iter().chain(flags)).map(|review| review.args)
    }

    #[test]
    fn dry_run_report_says_when_the_size_limit_is_off() {
        // Setup
        let off = ReviewConfig { max_diff_lines: None, ..ReviewConfig::default() };

        // Execute
        let without_limit = report_lines("Dry run.", &ReviewVerdict::FixedRulesOnly, &off, &[]);
        let with_limit = report_lines("Dry run.", &ReviewVerdict::FixedRulesOnly, &ReviewConfig::default(), &[]);

        // Assert
        assert_eq!(without_limit[..2], ["Dry run.", SIZE_LIMIT_OFF]);
        assert!(!with_limit.iter().any(|line| line == SIZE_LIMIT_OFF), "{with_limit:?}");
    }

    #[test]
    fn dry_run_report_names_allowed_model_attribution_above_the_verdict() {
        // Setup
        let note = ["Allowed:".to_owned(), "- commit 1111111: Co-Authored-By: Claude".to_owned()];

        // Execute
        let report = report_lines("Dry run.", &ReviewVerdict::FixedRulesOnly, &ReviewConfig::default(), &note);

        // Assert
        assert_eq!(report[..3], ["Dry run.", "Allowed:", "- commit 1111111: Co-Authored-By: Claude"]);
    }

    #[test]
    fn dry_run_naming_no_pull_request_or_commit_reviews_the_working_tree() {
        // Execute
        let args = parse(&["--dry-run"]).expect("args");

        // Assert
        assert!(args.reviews_working_tree());
    }

    #[test]
    fn dry_run_naming_a_pull_request_reviews_the_pull_request() {
        // Execute
        let args = parse(&["--dry-run", "--pr", "4"]).expect("args");

        // Assert
        assert!(!args.reviews_working_tree());
    }

    #[test]
    fn dry_run_naming_a_head_commit_reviews_its_pull_request() {
        // Execute
        let args = parse(&["--dry-run", "--head-sha", "abc123"]).expect("args");

        // Assert
        assert!(!args.reviews_working_tree());
    }

    #[test]
    fn working_tree_flags_need_a_dry_run_without_a_pull_request() {
        // Execute
        let base_without_dry_run = parse(&["--base", "main"]);
        let issue_with_pr = parse(&["--dry-run", "--pr", "4", "--issue", "12"]);
        let dry_run_with_ledger = parse(&["--dry-run", "--ledger", "verdicts.db"]);

        // Assert
        assert!(base_without_dry_run.is_err(), "--base needs --dry-run");
        assert!(issue_with_pr.is_err(), "--issue conflicts with --pr");
        assert!(dry_run_with_ledger.is_err(), "a dry run records nothing");
    }
}
