//! `egregore decision`: `ask`, `list`, `show`, `answer`, `record`, and `history`.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;

use egregore_domain::config::{ProjectConfig, TrackerKind};
use egregore_domain::daemon::comment_handover::issue_branch;
use egregore_domain::decision_scheme::PartBody;
use egregore_domain::error::{Error, Result};
use egregore_domain::guardrails::validate_requested_file;
use egregore_domain::ports::{
    DecisionFilter, DecisionLinks, DecisionRecord, DeliveryStatus, IssueId, LedgerStore, Notifier, RepoId,
    RequestedFile,
};
use egregore_domain::secrets::Secret;
use egregore_domain::web_links::{issue_url, pull_request_url, repo_web_url};
use egregore_engine::decisions::{
    AskRequest, RecordDecisionRequest, Reply, answer_decision, ask_decision_and_notify, decision_history,
    decisions_since, ensure_pending, format_decision_detail, format_decision_list, record_answered_decision, scheme_of,
};
use egregore_engine::time::epoch_secs_to_iso;
use egregore_ledger::SqliteLedger;
use egregore_runtime::daemon_log::{self, DaemonLogWriter, parse_time};
use egregore_runtime::git::{checkout_root, main_checkout_root, origin_url};
use egregore_runtime::herdr::HerdrAdapter;
use egregore_runtime::notify::{discord::DiscordNotifier, herdr::HerdrNotifier};

use crate::OutputFormat;
use crate::credentials::{missing_secret, secret};
use crate::wiring::{
    build_tracker, linear_adapter, load_optional_daemon_config, now_epoch_secs, open_ledger, resolve_ledger_path,
};

#[derive(Subcommand)]
pub(crate) enum DecisionAction {
    /// Record a pending decision for the maintainer from inside an `hc` terminal.
    Ask(AskArgs),
    /// List pending or recorded decisions.
    List(ListArgs),
    /// Print one recorded decision in full.
    Show {
        /// Decision ID.
        id: u64,
        /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
    /// Answer a pending decision and send the answer to the asking agent's terminal.
    Answer(AnswerArgs),
    /// Record an already-answered decision made in conversation outside `egregore decision ask`.
    Record(RecordArgs),
    /// List answered decisions, newest answer first.
    History(HistoryArgs),
}

#[derive(Args)]
pub(crate) struct AskArgs {
    /// Issue number, or a Linear identifier like `ENG-123`.
    issue: String,
    /// Question for the maintainer.
    #[arg(long, required_unless_present = "files")]
    question: Option<String>,
    /// What forced the question now.
    #[arg(long, required_unless_present = "files")]
    why: Option<String>,
    /// Candidate option (pass at least twice).
    #[arg(long = "option", required_unless_present = "files")]
    options: Vec<String>,
    /// Option the asking agent recommends.
    #[arg(long, required_unless_present = "files")]
    recommendation: Option<String>,
    /// Ask approval to change one file, and why (repeat once per file). Replaces the question and its options.
    #[arg(
        long = "file",
        num_args = 2,
        value_names = ["PATH", "REASON"],
        conflicts_with_all = ["question", "why", "options", "recommendation"]
    )]
    files: Vec<String>,
    /// Background the maintainer needs to decide without opening anything else.
    #[arg(long, default_value = "")]
    context: String,
    /// Checkout of the project the issue belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) for `[notify]`.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct ListArgs {
    /// Include answered decisions with their answers.
    #[arg(long)]
    all: bool,
    /// List only decisions asked or answered at or after this RFC 3339 time (implies --all).
    #[arg(long)]
    since: Option<String>,
    /// Print the listing as text, or as JSON with links for the Herdr panes.
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct HistoryArgs {
    /// Keep the decision with this number, or those whose question or answer holds every word.
    #[arg(long)]
    find: Option<String>,
    /// Print the history as text, or as JSON with links for the Herdr panes.
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct RecordArgs {
    /// Issue number, or a Linear identifier like `ENG-123`.
    issue: String,
    /// Question that was decided.
    #[arg(long)]
    question: String,
    /// Maintainer's decision.
    #[arg(long)]
    answer: String,
    /// Optional context explaining what was decided.
    #[arg(long, default_value = "")]
    context: String,
    /// Checkout of the project the issue belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct AnswerArgs {
    /// Decision ID.
    id: u64,
    /// Maintainer's answer text, or the note with --verdict.
    text: Option<String>,
    /// Approve or refuse an approval request.
    #[arg(long, value_enum)]
    verdict: Option<Verdict>,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Verdict {
    Approve,
    Refuse,
}

pub(crate) fn handle_decision(action: DecisionAction) -> Result<ExitCode> {
    match action {
        DecisionAction::Ask(args) => handle_ask(&args),
        DecisionAction::List(args) => handle_list(&args),
        DecisionAction::Show { id, ledger } => {
            let ledger = open_ledger(ledger.as_deref())?;
            show_decision(&ledger, id, now_epoch_secs())
        }
        DecisionAction::Answer(args) => handle_answer(&args),
        DecisionAction::Record(args) => {
            let ledger = open_ledger(args.ledger.as_deref())?;
            record_decision(&ledger, &args, now_epoch_secs())
        }
        DecisionAction::History(args) => handle_history(&args),
    }
}

fn handle_ask(args: &AskArgs) -> Result<ExitCode> {
    let terminal = env::var("HC_TERMINAL_ID").ok();
    if terminal.as_deref().map(str::trim).is_none_or(str::is_empty) {
        return Err(Error::Validation(
            "egregore decision ask must run inside an hc terminal (HC_TERMINAL_ID is not set)".to_owned(),
        ));
    }

    let root = checkout_root(&args.repo_path)?;
    let origin = origin_url(&root)?;
    let repo = RepoId::from_remote_url(&origin)?;
    let config = ProjectConfig::load_from_repo(&main_checkout_root(&root)?)?;
    let issue = IssueId::parse_for_tracker(&args.issue, config.tracker.kind)?;
    let files = requested_files(&args.files, &root)?;
    let links = decision_links(&config, &origin, &repo, &issue);
    let ledger = open_ledger(args.ledger.as_deref())?;
    let daemon_cfg = load_optional_daemon_config(args.config.as_deref())?;
    let launcher = HerdrAdapter::default();
    let log = daemon_log::default_path().ok().and_then(|p| DaemonLogWriter::new(io::stderr(), p).ok());

    let mut discord_notifier = None;
    let mut herdr_notifier = None;
    if let Some(notify) = daemon_cfg.as_ref().and_then(|cfg| cfg.notify.as_ref()) {
        if let Some(discord) = &notify.discord {
            match secret(Secret::DiscordBotToken) {
                Ok(Some(token)) => discord_notifier = Some(DiscordNotifier::new(token, discord.user_id.clone())),
                Ok(None) => drop(writeln!(
                    io::stderr().lock(),
                    "Warning: [notify.discord] configured, but {}",
                    missing_secret(Secret::DiscordBotToken)
                )),
                Err(err) => drop(writeln!(io::stderr().lock(), "Warning: cannot read DISCORD_BOT_TOKEN: {err}")),
            }
        }
        if let Some(herdr) = &notify.herdr {
            herdr_notifier = Some(HerdrNotifier::new(herdr.action));
        }
    }
    let mut notifiers: Vec<&dyn Notifier> = Vec::new();
    if let Some(d) = &discord_notifier {
        notifiers.push(d);
    }
    if let Some(h) = &herdr_notifier {
        notifiers.push(h);
    }

    let log_ref: Option<&dyn egregore_domain::ports::DaemonLog> = match &log {
        Some(w) => Some(w),
        None => None,
    };
    let outcome = ask_decision_and_notify(
        &ledger,
        Some(&launcher),
        &notifiers,
        log_ref,
        &AskRequest {
            repo: &repo,
            issue: &issue,
            terminal: terminal.as_deref(),
            question: args.question.as_deref().unwrap_or_default(),
            why: args.why.as_deref().unwrap_or_default(),
            options: &args.options,
            recommendation: args.recommendation.as_deref().unwrap_or_default(),
            context: &args.context,
            files: &files,
            links: &links,
            now_epoch_secs: now_epoch_secs(),
        },
    )?;
    for (channel, err) in &outcome.notification_errors {
        drop(writeln!(io::stderr().lock(), "Warning: {channel} notification failed: {err}"));
    }
    writeln!(io::stdout().lock(), "{}", outcome.id)?;
    Ok(ExitCode::SUCCESS)
}

fn handle_list(args: &ListArgs) -> Result<ExitCode> {
    let ledger = open_ledger(args.ledger.as_deref())?;
    let now = now_epoch_secs();
    let (decisions, none) = listed_decisions(&ledger, args)?;
    match args.format {
        OutputFormat::Json => print_json(args.ledger.as_deref(), &ledger, &decisions),
        OutputFormat::Text => print_list(&decisions, none, now),
    }
}

fn handle_history(args: &HistoryArgs) -> Result<ExitCode> {
    let ledger = open_ledger(args.ledger.as_deref())?;
    let now = now_epoch_secs();
    let answered = decision_history(ledger.list_decisions(DecisionFilter::All)?, args.find.as_deref());
    let none = if args.find.is_some() { "No answered decision matches." } else { "No decisions answered." };
    match args.format {
        OutputFormat::Json => print_json(args.ledger.as_deref(), &ledger, &answered),
        OutputFormat::Text => print_list(&answered, none, now),
    }
}

fn requested_files(values: &[String], root: &Path) -> Result<Vec<RequestedFile>> {
    values
        .chunks(2)
        .map(|pair| {
            let [path, reason] = pair else {
                return Err(Error::Validation("--file takes a path and a reason".to_owned()));
            };
            let path = path.trim();
            validate_requested_file(path, |path| root.join(path).is_dir())?;
            Ok(RequestedFile { path: path.to_owned(), reason: reason.clone() })
        })
        .collect()
}

fn decision_links(config: &ProjectConfig, origin: &str, repo: &RepoId, issue: &IssueId) -> DecisionLinks {
    DecisionLinks {
        forge: Some(config.forge.kind),
        repo_web_url: repo_web_url(&config.forge, origin, repo),
        issue_url: issue_link(config, origin, repo, issue),
        issue_title: issue_title(config, repo, issue),
    }
}

pub(crate) fn issue_link(config: &ProjectConfig, origin: &str, repo: &RepoId, issue: &IssueId) -> Option<String> {
    match config.tracker.kind {
        TrackerKind::Linear => {
            match linear_adapter(&config.tracker, load_optional_daemon_config(None).ok().flatten().as_ref())
                .and_then(|linear| linear.with_labels(config.labels.clone()).issue_url(issue))
            {
                Ok(url) => Some(url),
                Err(err) => {
                    drop(writeln!(io::stderr().lock(), "Warning: no link to {issue}: {err}"));
                    None
                }
            }
        }
        tracker @ (TrackerKind::GitHub | TrackerKind::GitLab | TrackerKind::Forgejo) => {
            repo_web_url(&config.forge, origin, repo).and_then(|base| issue_url(tracker, &base, issue))
        }
    }
}

fn issue_title(config: &ProjectConfig, repo: &RepoId, issue: &IssueId) -> Option<String> {
    match build_tracker(repo, config, None).and_then(|tracker| tracker.get_issue(issue)) {
        Ok(found) => Some(found.title),
        Err(err) => {
            drop(writeln!(io::stderr().lock(), "Warning: no title for {issue}: {err}"));
            None
        }
    }
}

fn listed_decisions(ledger: &SqliteLedger, args: &ListArgs) -> Result<(Vec<DecisionRecord>, &'static str)> {
    if !args.all && args.since.is_none() {
        return Ok((ledger.list_decisions(DecisionFilter::PendingOnly)?, "No pending decisions."));
    }
    let mut decisions = ledger.list_decisions(DecisionFilter::All)?;
    if let Some(since) = &args.since {
        decisions = decisions_since(decisions, parse_time(since)?);
    }
    Ok((decisions, "No decisions recorded."))
}

fn show_decision(ledger: &SqliteLedger, id: u64, now: u64) -> Result<ExitCode> {
    let decision =
        ledger.get_decision(id)?.ok_or_else(|| Error::Validation(format!("decision #{id} was not found")))?;
    writeln!(io::stdout().lock(), "{}", format_decision_detail(&decision, now))?;
    Ok(ExitCode::SUCCESS)
}

fn record_decision(ledger: &SqliteLedger, args: &RecordArgs, now: u64) -> Result<ExitCode> {
    let root = checkout_root(&args.repo_path)?;
    let repo = RepoId::from_remote_url(&origin_url(&root)?)?;
    let config = ProjectConfig::load_from_repo(&main_checkout_root(&root)?)?;
    let issue = IssueId::parse_for_tracker(&args.issue, config.tracker.kind)?;
    let decision = record_answered_decision(
        ledger,
        &RecordDecisionRequest {
            repo: &repo,
            issue: &issue,
            question: &args.question,
            answer: &args.answer,
            context: &args.context,
            now_epoch_secs: now,
        },
    )?;
    writeln!(io::stdout().lock(), "Recorded decision #{} for {repo} {issue}.", decision.id)?;
    Ok(ExitCode::SUCCESS)
}

fn print_json(ledger_opt: Option<&Path>, ledger: &SqliteLedger, decisions: &[DecisionRecord]) -> Result<ExitCode> {
    let ledger_path = resolve_ledger_path(ledger_opt)?;
    let views = decisions.iter().map(|d| DecisionView::of(d, ledger)).collect::<Result<Vec<_>>>()?;
    let listing = Listing { ledger: ledger_path.display().to_string(), decisions: views };
    let json = serde_json::to_string(&listing).map_err(|err| Error::Validation(err.to_string()))?;
    writeln!(io::stdout().lock(), "{json}")?;
    Ok(ExitCode::SUCCESS)
}

fn print_list(decisions: &[DecisionRecord], none: &str, now: u64) -> Result<ExitCode> {
    let mut out = io::stdout().lock();
    if decisions.is_empty() {
        writeln!(out, "{none}")?;
    }
    for line in format_decision_list(decisions, now) {
        writeln!(out, "{line}")?;
    }
    Ok(ExitCode::SUCCESS)
}

fn handle_answer(args: &AnswerArgs) -> Result<ExitCode> {
    let ledger = open_ledger(args.ledger.as_deref())?;
    let decision = ledger
        .get_decision(args.id)?
        .ok_or_else(|| Error::Validation(format!("decision #{} was not found", args.id)))?;
    ensure_pending(&decision)?;
    let launcher = HerdrAdapter::default();
    let note = args.text.as_deref().unwrap_or_default();
    let reply = match args.verdict {
        Some(Verdict::Approve) => Reply::Verdict { approve: true, note },
        Some(Verdict::Refuse) => Reply::Verdict { approve: false, note },
        None => Reply::Text(note),
    };

    let outcome = answer_decision(&ledger, &launcher, args.id, reply, now_epoch_secs())?;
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

#[derive(Serialize)]
struct Listing {
    ledger: String,
    decisions: Vec<DecisionView>,
}

#[derive(Serialize)]
struct DecisionView {
    id: u64,
    kind: &'static str,
    repo: String,
    issue: String,
    issue_url: Option<String>,
    issue_title: Option<String>,
    pull_request_url: Option<String>,
    terminal: String,
    asked_at: String,
    question: String,
    background: String,
    options: Vec<String>,
    recommendation: String,
    files: Vec<RequestedFile>,
    parts: Vec<PartView>,
    answer: Option<AnswerView>,
}

#[derive(Serialize)]
struct PartView {
    label: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<Vec<String>>,
}

#[derive(Serialize)]
struct AnswerView {
    text: String,
    answered_at: String,
    delivery: &'static str,
}

impl DecisionView {
    fn of(decision: &DecisionRecord, ledger: &dyn LedgerStore) -> Result<Self> {
        let issue = decision.issue.to_string();
        let display = format!("{} {issue}", decision.repo);
        let parts = scheme_of(decision, &display)
            .parts()
            .into_iter()
            .map(|part| match part.body {
                PartBody::Text(text) => PartView { label: part.label, text: Some(text.to_owned()), items: None },
                PartBody::Numbered(items) => PartView { label: part.label, text: None, items: Some(items.to_vec()) },
            })
            .collect();
        Ok(Self {
            id: decision.id,
            kind: if decision.is_approval() { "approval" } else { "decision" },
            repo: decision.repo.to_string(),
            issue,
            issue_url: decision.links.issue_url.clone(),
            issue_title: decision.links.issue_title.clone(),
            pull_request_url: open_pull_request_url(decision, ledger)?,
            terminal: decision.terminal.clone(),
            asked_at: epoch_secs_to_iso(decision.asked_at_epoch_secs),
            question: decision.question.clone(),
            background: decision.context.clone(),
            options: decision.options.clone(),
            recommendation: decision.recommendation.clone(),
            files: decision.files.clone(),
            parts,
            answer: decision.answer.as_ref().map(|answer| AnswerView {
                text: answer.text.clone(),
                answered_at: epoch_secs_to_iso(answer.answered_at_epoch_secs),
                delivery: answer.delivery.as_str(),
            }),
        })
    }
}

fn open_pull_request_url(decision: &DecisionRecord, ledger: &dyn LedgerStore) -> Result<Option<String>> {
    if decision.answer.is_some() {
        return Ok(None);
    }
    let (Some(forge), Some(base)) = (decision.links.forge, decision.links.repo_web_url.as_deref()) else {
        return Ok(None);
    };
    let number = ledger.open_pull_request_on_branch(&decision.repo, &issue_branch(&decision.issue))?;
    Ok(number.map(|number| pull_request_url(forge, base, number)))
}
