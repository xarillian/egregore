//! CLI subcommands for agent-to-maintainer decisions: `ask`, `decisions`, and `answer`.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand};

use egregore_adapters::git::{checkout_root, origin_url};
use egregore_adapters::herdr::HerdrAdapter;
use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{DecisionFilter, DeliveryStatus, IssueId, LedgerStore, RepoId};
use egregore_engine::decisions::{
    AskRequest, answer_decision, ask_decision, ensure_pending, format_decision_detail, format_decision_list,
};

use crate::{build_tracker, load_optional_daemon_config, now_epoch_secs, open_ledger};

#[derive(Args)]
pub(crate) struct AskArgs {
    /// Issue number, or a Linear identifier like `ENG-123`.
    issue: String,
    /// Question for the maintainer.
    #[arg(long)]
    question: String,
    /// Candidate option (pass at least twice).
    #[arg(long = "option", required = true)]
    options: Vec<String>,
    /// Option the asking agent recommends.
    #[arg(long)]
    recommendation: String,
    /// Free-text context explaining what came up and why.
    #[arg(long, default_value = "")]
    context: String,
    /// Checkout of the project the issue belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct DecisionsArgs {
    /// Include answered decisions with their answers.
    #[arg(long)]
    all: bool,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
    #[arg(long, global = true)]
    ledger: Option<PathBuf>,
    #[command(subcommand)]
    action: Option<DecisionsAction>,
}

#[derive(Subcommand)]
enum DecisionsAction {
    /// Print one recorded decision in full.
    Show {
        /// Decision ID.
        id: u64,
    },
}

#[derive(Args)]
pub(crate) struct AnswerArgs {
    /// Decision ID.
    id: u64,
    /// Maintainer's answer text.
    text: String,
    /// Checkout of the project the decision belongs to.
    #[arg(long)]
    repo_path: Option<PathBuf>,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) used to locate project checkouts.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

pub(crate) fn handle_ask(args: &AskArgs) -> Result<ExitCode> {
    let terminal = env::var("HC_TERMINAL_ID").ok();
    if terminal.as_deref().map(str::trim).is_none_or(str::is_empty) {
        return Err(Error::Validation(
            "egregore ask must run inside an hc terminal (HC_TERMINAL_ID is not set)".to_owned(),
        ));
    }

    let root = checkout_root(&args.repo_path)?;
    let repo = RepoId::from_remote_url(&origin_url(&root)?)?;
    let config = ProjectConfig::load_from_repo(&root)?;
    let issue = IssueId::parse_for_tracker(&args.issue, config.tracker.kind)?;
    let tracker = build_tracker(&repo, &config)?;
    let ledger = open_ledger(args.ledger.as_deref())?;

    let id = ask_decision(
        tracker.as_ref(),
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &issue,
            terminal: terminal.as_deref(),
            question: &args.question,
            options: &args.options,
            recommendation: &args.recommendation,
            context: &args.context,
            now_epoch_secs: now_epoch_secs(),
        },
    )?;
    writeln!(io::stdout().lock(), "{id}")?;
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn handle_decisions(args: &DecisionsArgs) -> Result<ExitCode> {
    let ledger = open_ledger(args.ledger.as_deref())?;
    let now = now_epoch_secs();
    let mut out = io::stdout().lock();

    if let Some(DecisionsAction::Show { id }) = args.action {
        let decision =
            ledger.get_decision(id)?.ok_or_else(|| Error::Validation(format!("decision #{id} was not found")))?;
        writeln!(out, "{}", format_decision_detail(&decision, now))?;
        return Ok(ExitCode::SUCCESS);
    }

    let filter = if args.all { DecisionFilter::All } else { DecisionFilter::PendingOnly };
    let decisions = ledger.list_decisions(filter)?;
    if decisions.is_empty() {
        let message = if args.all { "No decisions recorded." } else { "No pending decisions." };
        writeln!(out, "{message}")?;
        return Ok(ExitCode::SUCCESS);
    }
    for line in format_decision_list(&decisions, now) {
        writeln!(out, "{line}")?;
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn handle_answer(args: &AnswerArgs) -> Result<ExitCode> {
    let ledger = open_ledger(args.ledger.as_deref())?;
    let decision = ledger
        .get_decision(args.id)?
        .ok_or_else(|| Error::Validation(format!("decision #{} was not found", args.id)))?;
    ensure_pending(&decision)?;
    let cwd = env::current_dir()?;
    let daemon_cfg = load_optional_daemon_config(args.config.as_deref())?;
    let project_root = resolve_project_checkout(&decision.repo, args.repo_path.as_deref(), &cwd, daemon_cfg.as_ref())?;
    let project_config = ProjectConfig::load_from_repo(&project_root)?;
    let tracker = build_tracker(&decision.repo, &project_config)?;
    let launcher = HerdrAdapter::default();

    let outcome = answer_decision(tracker.as_ref(), &ledger, &launcher, args.id, &args.text, now_epoch_secs())?;
    let mut out = io::stdout().lock();
    match outcome.delivery {
        DeliveryStatus::Delivered => {
            writeln!(out, "Answered decision #{} and sent the answer to {}.", args.id, outcome.decision.terminal)?;
        }
        DeliveryStatus::Undelivered => {
            writeln!(
                out,
                "Answered decision #{}, but terminal {} is gone. Marked undelivered.",
                args.id, outcome.decision.terminal
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn resolve_project_checkout(
    target_repo: &RepoId,
    explicit_repo_path: Option<&Path>,
    cwd: &Path,
    daemon_cfg: Option<&DaemonConfig>,
) -> Result<PathBuf> {
    if let Some(path) = explicit_repo_path {
        return checkout_root(path);
    }
    if let Ok(root) = checkout_root(cwd)
        && let Ok(url) = origin_url(&root)
        && let Ok(repo) = RepoId::from_remote_url(&url)
        && &repo == target_repo
    {
        return Ok(root);
    }
    if let Some(cfg) = daemon_cfg {
        for entry in &cfg.projects {
            if RepoId::parse(&entry.repo).ok().as_ref() == Some(target_repo) && entry.path.exists() {
                return Ok(entry.path.clone());
            }
        }
    }
    Err(Error::Config(format!(
        "cannot locate checkout for {target_repo}. Pass --repo-path <path> or register it in config.toml"
    )))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use egregore_domain::daemon::DaemonConfig;
    use egregore_domain::ports::RepoId;

    use super::resolve_project_checkout;

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "egregore-cli-decisions-{prefix}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        fs::canonicalize(dir).expect("canonicalize")
    }

    fn init_repo_with_origin(dir: &PathBuf, origin: &str) {
        let run = |args: &[&str]| {
            let status = Command::new("git").args(args).current_dir(dir).status().expect("git");
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "--quiet"]);
        run(&["remote", "add", "origin", origin]);
    }

    #[test]
    fn resolve_project_checkout_prefers_explicit_then_cwd_then_daemon_config() {
        let base = temp_dir("resolve");
        let explicit = base.join("explicit");
        let cwd = base.join("cwd");
        let configured = base.join("configured");
        for dir in [&explicit, &cwd, &configured] {
            fs::create_dir_all(dir).expect("mkdir");
        }
        init_repo_with_origin(&explicit, "https://github.com/acme/explicit.git");
        init_repo_with_origin(&cwd, "https://github.com/acme/target.git");

        let target = RepoId::parse("acme/target").expect("repo");
        let other = RepoId::parse("acme/other").expect("other");
        let cfg = DaemonConfig::parse(&format!(
            "[[projects]]\nrepo = \"acme/target\"\npath = \"{}\"\n",
            configured.display()
        ))
        .expect("cfg");

        assert_eq!(resolve_project_checkout(&target, Some(&explicit), &cwd, Some(&cfg)).expect("explicit"), explicit);
        assert_eq!(resolve_project_checkout(&target, None, &cwd, Some(&cfg)).expect("cwd"), cwd);
        assert_eq!(resolve_project_checkout(&target, None, &base, Some(&cfg)).expect("cfg"), configured);
        assert!(resolve_project_checkout(&other, None, &base, Some(&cfg)).is_err());

        drop(fs::remove_dir_all(&base));
    }
}
