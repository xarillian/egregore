//! `egregore divine`: approvals, questions, and board threads.

mod approval;
mod posts;
mod proposals;
mod questions;
mod threads;
mod views;

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand, ValueEnum};
use egregore_contracts::divining_capnp as dc;
use egregore_contracts::error::Result;
use egregore_contracts::xdg::{BOARD_SOCKET_ENV, runtime_socket_path};
use egregore_divining_domain::AuthorRole;
use egregore_divining_store::{DiviningStore, migrate_from_legacy_ledger};
use egregore_factory_ledger::SqliteLedger;

#[derive(Subcommand)]
pub(crate) enum DivineAction {
    /// Ask the operator to approve exact file changes.
    Approval(approval::ApprovalArgs),
    /// Ask the aeon a question. It never shows on the board.
    Ask(questions::AskArgs),
    /// Reply to a thread, or answer a question.
    Reply(threads::ReplyArgs),
    /// Put a decision, a spec, or a note before the operator.
    Post(Box<posts::PostArgs>),
    /// List the open threads and questions, or all of them.
    List(threads::ListArgs),
    /// Show a thread with its attachments, verdicts, and replies, or a question with its answer.
    Show(threads::ShowArgs),
    /// Search threads across titles, bodies, attachments, and replies.
    Search(threads::SearchArgs),
    /// Replace the tags you gave a thread you started. The board's own tags, such as `approval`, stay.
    Tag(threads::TagArgs),
    /// Submit a typed verdict on an attachment.
    Verdict(threads::VerdictArgs),
    /// Record an already-settled conversational outcome as a resolved thread.
    Record(posts::RecordArgs),
    /// Migrate legacy `decisions`, `decision_notifications`, `notification_cursors`, and `spec_reviews`.
    Migrate(MigrateArgs),
    /// List, approve, or reject pending rank weight proposals that the daemon learned from your attention.
    Proposals {
        #[command(subcommand)]
        action: proposals::ProposalAction,
    },
}

#[derive(Args)]
pub(crate) struct CommonTarget {
    /// Path to `egregore.db` (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    db: Option<PathBuf>,
    /// Path to a live `divining` Unix socket (defaults to `$XDG_RUNTIME_DIR/egregore/divining.sock`).
    #[arg(long)]
    socket: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum CliRole {
    Servitor,
    Aeon,
    Operator,
    Swarm,
    Factory,
    Bridge,
    System,
}

impl From<CliRole> for AuthorRole {
    fn from(value: CliRole) -> Self {
        match value {
            CliRole::Servitor => Self::Servitor,
            CliRole::Aeon => Self::Aeon,
            CliRole::Operator => Self::Operator,
            CliRole::Swarm => Self::Swarm,
            CliRole::Factory => Self::Factory,
            CliRole::Bridge => Self::Bridge,
            CliRole::System => Self::System,
        }
    }
}

#[derive(Args)]
pub(crate) struct MigrateArgs {
    /// Source legacy ledger path (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    from: Option<PathBuf>,
    /// Target `divining.db` path (defaults to `$XDG_DATA_HOME/egregore/divining.db`).
    #[arg(long)]
    db: Option<PathBuf>,
}

enum Transport {
    Rpc(PathBuf),
    Direct(PathBuf),
}

fn select_transport(target: &CommonTarget) -> Result<Transport> {
    if let Some(db) = &target.db {
        return Ok(Transport::Direct(db.clone()));
    }
    if let Some(sock) = &target.socket {
        return Ok(Transport::Rpc(sock.clone()));
    }
    // An agent the daemon launched posts only through its own socket, never straight to the database.
    if let Some(agent_sock) = env::var_os(BOARD_SOCKET_ENV).filter(|sock| !sock.is_empty()) {
        return Ok(Transport::Rpc(PathBuf::from(agent_sock)));
    }
    if let Ok(default_sock) = runtime_socket_path("divining")
        && default_sock.exists()
        && std::os::unix::net::UnixStream::connect(&default_sock).is_ok()
    {
        return Ok(Transport::Rpc(default_sock));
    }
    Ok(Transport::Direct(DiviningStore::default_path()?))
}

pub(crate) fn handle_divine(action: DivineAction) -> Result<ExitCode> {
    match action {
        DivineAction::Approval(args) => approval::handle_approval(&args),
        DivineAction::Ask(args) => questions::handle_ask(&args),
        DivineAction::Reply(args) => threads::handle_reply(&args),
        DivineAction::Post(args) => posts::handle_post(&args),
        DivineAction::List(args) => threads::handle_list(&args),
        DivineAction::Show(args) => threads::handle_show(&args),
        DivineAction::Search(args) => threads::handle_search(&args),
        DivineAction::Tag(args) => threads::handle_tag(&args),
        DivineAction::Verdict(args) => threads::handle_verdict(&args),
        DivineAction::Record(args) => posts::handle_record(&args),
        DivineAction::Migrate(args) => handle_migrate(&args),
        DivineAction::Proposals { action } => proposals::handle_proposals(action),
    }
}

fn run_with_rpc<T>(sock: &Path, op: impl AsyncFnOnce(dc::divining_service::Client) -> Result<T>) -> Result<T> {
    crate::rpc::call(sock, op)
}

fn handle_migrate(args: &MigrateArgs) -> Result<ExitCode> {
    let from = match &args.from {
        Some(p) => p.clone(),
        None => SqliteLedger::default_path()?,
    };
    let to = match &args.db {
        Some(p) => p.clone(),
        None => DiviningStore::default_path()?,
    };
    let store = DiviningStore::open(&to)?;
    let report = migrate_from_legacy_ledger(&from, &store)?;
    writeln!(
        io::stdout().lock(),
        "Migrated {} decisions ({} skipped), {} spec reviews ({} skipped).",
        report.decisions_migrated,
        report.decisions_skipped,
        report.spec_reviews_migrated,
        report.spec_reviews_skipped,
    )?;
    Ok(ExitCode::SUCCESS)
}
