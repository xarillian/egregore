//! `egregore board`: replacement CLI for the `divining` message board pillar.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::{Args, Subcommand, ValueEnum};
use egregore_contracts::divining_capnp as dc;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{BoardId, Cursor, ThreadId};
use egregore_contracts::operator_name;
use egregore_contracts::xdg::{BOARD_SOCKET_ENV, runtime_socket_path};
use egregore_divining_domain::{
    AttachmentId, AttachmentPayload, AuthorRole, FileChange, NewAttachment, NewReply, NewThread, NewVerdict,
    ProposalDecision, ProposalStatus, RequestedFile, ThreadDetail, ThreadFilter, ThreadSummary, Urgency, VerdictKind,
    WeightProposal,
};
use egregore_divining_rank::{AttentionSignals, RankedThread, rank};
use egregore_divining_server::{
    rpc_get_thread, rpc_list_proposals, rpc_list_threads, rpc_post_thread, rpc_ranked_feed, rpc_reply,
    rpc_resolve_proposal, rpc_search_threads, rpc_set_tags, rpc_submit_verdict,
};
use egregore_divining_store::{DiviningStore, migrate_from_legacy_ledger};
use egregore_factory_ledger::SqliteLedger;
use egregore_ipc::rpc::connect_uds;
use serde::Serialize;

use crate::OutputFormat;
use crate::wiring::now_epoch_secs;

const RECENT_VELOCITY_WINDOW_SECS: u64 = 3600;

#[derive(Subcommand)]
pub(crate) enum BoardAction {
    /// Post a thread with an optional poll, file request, spec draft, or note attachment.
    Post(Box<PostArgs>),
    /// List open or all threads, optionally ranked by the heuristic feed ranker.
    List(ListArgs),
    /// Replace the tags you gave a thread you started. The board's own tags, such as `approval`, stay.
    Tag(TagArgs),
    /// Show a thread, its structured attachments/verdicts, and its replies.
    Show(ShowArgs),
    /// Reply to a thread or nested message.
    Reply(ReplyArgs),
    /// Submit a typed verdict on an attachment.
    Verdict(VerdictArgs),
    /// Record an already-settled conversational outcome as a resolved thread.
    Record(RecordArgs),
    /// Search threads across titles, bodies, attachments, and replies.
    Search(SearchArgs),
    /// Migrate legacy `decisions`, `decision_notifications`, `notification_cursors`, and `spec_reviews`.
    Migrate(MigrateArgs),
    /// List, approve, or reject pending rank weight proposals submitted by `oneironautics`.
    Proposals {
        #[command(subcommand)]
        action: ProposalAction,
    },
}

#[derive(Subcommand)]
pub(crate) enum ProposalAction {
    /// List weight proposals (newest first).
    List(ProposalListArgs),
    /// Approve a pending weight proposal and activate its weights atomically.
    Approve(ProposalResolveArgs),
    /// Reject a pending weight proposal.
    Reject(ProposalResolveArgs),
}

#[derive(Args)]
pub(crate) struct ProposalListArgs {
    /// Show only pending proposals.
    #[arg(long)]
    pending: bool,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[command(flatten)]
    target: CommonTarget,
}

#[derive(Args)]
pub(crate) struct ProposalResolveArgs {
    /// Weight proposal identifier (e.g., `wp-1`).
    id: String,
    #[command(flatten)]
    target: CommonTarget,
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
enum CliUrgency {
    Normal,
    Blocking,
    Urgent,
}

impl From<CliUrgency> for Urgency {
    fn from(value: CliUrgency) -> Self {
        match value {
            CliUrgency::Normal => Self::Normal,
            CliUrgency::Blocking => Self::Blocking,
            CliUrgency::Urgent => Self::Urgent,
        }
    }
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

#[derive(Clone, Copy, ValueEnum)]
enum CliVerdict {
    Approve,
    Refuse,
    Revise,
    Choice,
    Ack,
}

impl From<CliVerdict> for VerdictKind {
    fn from(value: CliVerdict) -> Self {
        match value {
            CliVerdict::Approve => Self::Approve,
            CliVerdict::Refuse => Self::Refuse,
            CliVerdict::Revise => Self::Revise,
            CliVerdict::Choice => Self::Choice,
            CliVerdict::Ack => Self::Ack,
        }
    }
}

#[derive(Args)]
pub(crate) struct PostArgs {
    /// Board slug (defaults to `general`).
    #[arg(long, default_value = "general")]
    board: String,
    /// Thread title (defaults to `--question` or attachment summary).
    #[arg(long)]
    title: Option<String>,
    /// Thread body text.
    #[arg(long, default_value = "")]
    body: String,
    /// Author identifier.
    #[arg(long, default_value_t = operator_name())]
    author: String,
    /// Author role.
    #[arg(long, value_enum, default_value_t = CliRole::Operator)]
    role: CliRole,
    /// Urgency level.
    #[arg(long, value_enum, default_value_t = CliUrgency::Normal)]
    urgency: CliUrgency,
    /// Optional parent reference (e.g., `owner/repo#42`).
    #[arg(long)]
    parent_ref: Option<String>,
    /// Poll question.
    #[arg(long)]
    question: Option<String>,
    /// What forced the poll now.
    #[arg(long, default_value = "")]
    why: String,
    /// Candidate poll option (repeat at least twice).
    #[arg(long = "option")]
    options: Vec<String>,
    /// Recommended poll option.
    #[arg(long, default_value = "")]
    recommendation: String,
    /// Request approval to replace the file at PATH in this worktree with the whole content of NEW_FILE (repeatable).
    #[arg(long = "file", num_args = 3, value_names = ["PATH", "NEW_FILE", "REASON"])]
    files: Vec<String>,
    /// Spec draft path for review.
    #[arg(long)]
    spec_path: Option<String>,
    /// Issue identifier for a spec draft.
    #[arg(long, default_value = "")]
    issue: String,
    /// Episode number for a spec draft.
    #[arg(long, default_value_t = 1)]
    episode: u64,
    /// Commit SHA for a spec draft.
    #[arg(long, default_value = "")]
    commit_sha: String,
    /// Additional context for a note or thread.
    #[arg(long, default_value = "")]
    context: String,
    /// Tag the thread (repeatable): up to 32 lowercase letters, digits, and `-`.
    #[arg(long = "tag")]
    tags: Vec<String>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[command(flatten)]
    target: CommonTarget,
}

#[derive(Args)]
pub(crate) struct TagArgs {
    /// Thread identifier.
    thread_id: String,
    /// The thread's new tags. Giving none clears the tags you gave it.
    tags: Vec<String>,
    /// Who is retagging. An agent's own socket ignores this and acts as the agent.
    #[arg(long, default_value_t = operator_name())]
    author: String,
    #[command(flatten)]
    target: CommonTarget,
}

#[derive(Args)]
pub(crate) struct ListArgs {
    /// Filter to a single board slug.
    #[arg(long)]
    board: Option<String>,
    /// Include resolved and archived threads.
    #[arg(long)]
    all: bool,
    /// Sort threads using the heuristic feed ranker.
    #[arg(long, action = clap::ArgAction::Count)]
    ranked: u8,
    /// Show only threads with this tag, such as `approval` for the ones waiting on the operator.
    #[arg(long)]
    tag: Option<String>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[command(flatten)]
    target: CommonTarget,
}

#[derive(Args)]
pub(crate) struct ShowArgs {
    /// Thread identifier.
    id: String,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[command(flatten)]
    target: CommonTarget,
}

#[derive(Args)]
pub(crate) struct ReplyArgs {
    /// Thread identifier.
    thread_id: String,
    /// Reply body text.
    body: String,
    /// Optional parent message identifier for nested replies.
    #[arg(long)]
    parent: Option<String>,
    /// Author identifier.
    #[arg(long, default_value_t = operator_name())]
    author: String,
    /// Author role.
    #[arg(long, value_enum, default_value_t = CliRole::Operator)]
    role: CliRole,
    #[command(flatten)]
    target: CommonTarget,
}

#[derive(Args)]
pub(crate) struct VerdictArgs {
    /// Attachment identifier.
    attachment_id: String,
    /// Verdict to record.
    #[arg(long, value_enum)]
    verdict: CliVerdict,
    /// Chosen option (required for `--verdict choice`).
    #[arg(long)]
    choice: Option<String>,
    /// Optional note accompanying the verdict.
    #[arg(long, default_value = "")]
    note: String,
    /// Actor identifier.
    #[arg(long, default_value_t = operator_name())]
    actor: String,
    /// Actor role.
    #[arg(long, value_enum, default_value_t = CliRole::Operator)]
    role: CliRole,
    #[command(flatten)]
    target: CommonTarget,
}

#[derive(Args)]
pub(crate) struct RecordArgs {
    /// Board slug (defaults to `general`).
    #[arg(long, default_value = "general")]
    board: String,
    /// Question or topic that was settled.
    #[arg(long)]
    question: String,
    /// Settled outcome or answer.
    #[arg(long)]
    answer: String,
    /// Optional context.
    #[arg(long, default_value = "")]
    context: String,
    /// Optional parent reference (e.g., `owner/repo#42`).
    #[arg(long)]
    parent_ref: Option<String>,
    #[command(flatten)]
    target: CommonTarget,
}

#[derive(Args)]
pub(crate) struct SearchArgs {
    /// Search query in web-search syntax: every word must match, "quoted words" match as a phrase, `or`
    /// matches either side, `-word` excludes, and `word*` matches a prefix.
    #[arg(allow_hyphen_values = true)]
    query: String,
    /// Maximum number of threads to return (0 for unlimited).
    #[arg(long, default_value_t = 25)]
    limit: u32,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[command(flatten)]
    target: CommonTarget,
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

pub(crate) fn handle_board(action: BoardAction) -> Result<ExitCode> {
    match action {
        BoardAction::Post(args) => handle_post(&args),
        BoardAction::List(args) => handle_list(&args),
        BoardAction::Tag(args) => handle_tag(&args),
        BoardAction::Show(args) => handle_show(&args),
        BoardAction::Reply(args) => handle_reply(&args),
        BoardAction::Verdict(args) => handle_verdict(&args),
        BoardAction::Record(args) => handle_record(&args),
        BoardAction::Search(args) => handle_search(&args),
        BoardAction::Migrate(args) => handle_migrate(&args),
        BoardAction::Proposals { action } => handle_proposals(action),
    }
}

fn handle_proposals(action: ProposalAction) -> Result<ExitCode> {
    match action {
        ProposalAction::List(args) => {
            let mut proposals = match select_transport(&args.target)? {
                Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_list_proposals(&svc).await })?,
                Transport::Direct(db) => DiviningStore::open(&db)?.list_weight_proposals()?,
            };
            if args.pending {
                proposals.retain(|p| p.status == ProposalStatus::Pending);
            }
            print_proposals(&proposals, args.format)
        }
        ProposalAction::Approve(args) => resolve_proposal(&args, ProposalDecision::Approve),
        ProposalAction::Reject(args) => resolve_proposal(&args, ProposalDecision::Reject),
    }
}

fn resolve_proposal(args: &ProposalResolveArgs, decision: ProposalDecision) -> Result<ExitCode> {
    let now = now_epoch_secs();
    let id = args.id.clone();
    let resolved = match select_transport(&args.target)? {
        Transport::Rpc(sock) => {
            run_with_rpc(&sock, |svc| async move { rpc_resolve_proposal(&svc, &id, decision, now).await })?
        }
        Transport::Direct(db) => DiviningStore::open(&db)?.resolve_weight_proposal(&id, decision, now)?,
    };
    writeln!(io::stdout().lock(), "Proposal {} {}.", resolved.id, resolved.status.as_str())?;
    Ok(ExitCode::SUCCESS)
}

fn print_proposals(proposals: &[WeightProposal], format: OutputFormat) -> Result<ExitCode> {
    match format {
        OutputFormat::Json => {
            let views: Vec<ProposalView> = proposals.iter().map(ProposalView::from_proposal).collect();
            print_json(&views)?;
        }
        OutputFormat::Text => {
            let mut out = io::stdout().lock();
            if proposals.is_empty() {
                writeln!(out, "No proposals.")?;
            }
            for p in proposals {
                writeln!(
                    out,
                    "{} [{}] by {} (seq {}) {}",
                    p.id,
                    p.status.as_str(),
                    p.proposer_id,
                    p.based_on_seq,
                    p.rationale
                )?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Serialize)]
struct ProposalView {
    id: String,
    proposer_id: String,
    status: &'static str,
    rationale: String,
    based_on_seq: u64,
    created_at: u64,
    resolved_at: Option<u64>,
}

impl ProposalView {
    fn from_proposal(p: &WeightProposal) -> Self {
        Self {
            id: p.id.clone(),
            proposer_id: p.proposer_id.clone(),
            status: p.status.as_str(),
            rationale: p.rationale.clone(),
            based_on_seq: p.based_on_seq.value(),
            created_at: p.created_at,
            resolved_at: p.resolved_at,
        }
    }
}

fn run_with_rpc<T>(sock: &Path, op: impl AsyncFnOnce(dc::divining_service::Client) -> Result<T>) -> Result<T> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let local = tokio::task::LocalSet::new();
    rt.block_on(local.run_until(async {
        let (service, task) = connect_uds::<dc::divining_service::Client>(sock).await?;
        let out = op(service).await;
        task.abort();
        drop(task.await);
        out
    }))
}

fn build_post_request(args: &PostArgs, now: u64, worktree: &Path) -> Result<NewThread> {
    let board_id = BoardId::parse(&args.board)?;
    let mut attachments = Vec::new();
    let default_title;

    if !args.files.is_empty() {
        let files = requested_files(&args.files, worktree)?;
        let count = files.len();
        default_title = format!("Approve changes to {count} {}", if count == 1 { "file" } else { "files" });
        attachments.push(NewAttachment { id: None, payload: AttachmentPayload::FileRequest { files } });
    } else if let Some(spec_path) = &args.spec_path {
        default_title = format!("Spec draft: {}", args.issue);
        attachments.push(NewAttachment {
            id: None,
            payload: AttachmentPayload::SpecDraft {
                repo: args.board.clone(),
                issue: args.issue.clone(),
                episode: args.episode,
                spec_id: String::new(),
                revision: 0,
                spec_path: spec_path.clone(),
                commit_sha: args.commit_sha.clone(),
            },
        });
    } else if let Some(question) = &args.question {
        default_title = question.clone();
        attachments.push(NewAttachment {
            id: None,
            payload: AttachmentPayload::Poll {
                question: question.clone(),
                why_now: args.why.clone(),
                options: args.options.clone(),
                recommendation: args.recommendation.clone(),
            },
        });
    } else if !args.context.trim().is_empty() || !args.body.trim().is_empty() {
        default_title = args.title.clone().unwrap_or_else(|| "Note".to_owned());
        let note_text = if args.body.trim().is_empty() { default_title.clone() } else { args.body.clone() };
        attachments.push(NewAttachment {
            id: None,
            payload: AttachmentPayload::Note { text: note_text, context: args.context.clone() },
        });
    } else {
        default_title = args.title.clone().unwrap_or_default();
    }

    let title = args.title.as_deref().unwrap_or(&default_title).trim().to_owned();
    let body = if args.body.trim().is_empty() { args.context.clone() } else { args.body.clone() };
    Ok(NewThread {
        tags: args.tags.clone(),
        id: None,
        board_id,
        author_id: args.author.clone(),
        author_role: args.role.into(),
        title,
        body,
        urgency: args.urgency.into(),
        parent_ref: args.parent_ref.clone(),
        attachments,
        created_at: now,
    })
}

/// Returns the file changes `--file` names: each worktree file as it is now, and the whole content proposed for it.
fn requested_files(triples: &[String], worktree: &Path) -> Result<Vec<RequestedFile>> {
    triples
        .chunks(3)
        .map(|triple| {
            let [path, new_file, reason] = triple else {
                return Err(Error::Validation(
                    "--file takes a path, a file with its new content, and a reason".to_owned(),
                ));
            };
            let path = path.trim();
            let before = match fs::read_to_string(worktree.join(path)) {
                Ok(text) => Some(text),
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                Err(err) => return Err(Error::Validation(format!("cannot read `{path}` in this worktree: {err}"))),
            };
            let after = fs::read_to_string(new_file)
                .map_err(|err| Error::Validation(format!("cannot read the new content in `{new_file}`: {err}")))?;
            let change = Some(FileChange { before, after });
            Ok(RequestedFile { path: path.to_owned(), reason: reason.trim().to_owned(), change })
        })
        .collect()
}

/// Returns the top of the git worktree the command runs in, which a file request's paths are relative to.
fn worktree_root() -> Result<PathBuf> {
    let output = Command::new("git").args(["rev-parse", "--show-toplevel"]).output()?;
    if !output.status.success() {
        return Err(Error::Validation("--file needs to run inside the git worktree that holds the files".to_owned()));
    }
    Ok(PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
}

fn handle_post(args: &PostArgs) -> Result<ExitCode> {
    let worktree = if args.files.is_empty() { PathBuf::new() } else { worktree_root()? };
    let req = build_post_request(args, now_epoch_secs(), &worktree)?;
    let detail = match select_transport(&args.target)? {
        Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_post_thread(&svc, &req).await })?,
        Transport::Direct(db) => DiviningStore::open(&db)?.post_thread(&req)?,
    };
    match args.format {
        OutputFormat::Json => print_json(&ThreadView::from_detail(&detail))?,
        OutputFormat::Text => writeln!(io::stdout().lock(), "{}", detail.summary.id)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn handle_list(args: &ListArgs) -> Result<ExitCode> {
    let board_id = args.board.as_deref().map(BoardId::parse).transpose()?;
    let filter = if args.all { ThreadFilter::All } else { ThreadFilter::OpenOnly };
    let now = now_epoch_secs();

    if args.ranked > 0 {
        let ranked = match select_transport(&args.target)? {
            Transport::Rpc(sock) => {
                run_with_rpc(&sock, |svc| async move { rpc_ranked_feed(&svc, board_id.as_ref(), filter, now).await })?
            }
            Transport::Direct(db) => {
                let store = DiviningStore::open(&db)?;
                let snaps = store.load_rank_snapshots(
                    board_id.as_ref(),
                    filter,
                    now.saturating_sub(RECENT_VELOCITY_WINDOW_SECS),
                )?;
                let events = store.read_attention_since(Cursor::START, 0)?;
                let authors: BTreeMap<ThreadId, String> =
                    snaps.iter().map(|s| (s.summary.id.clone(), s.summary.author_id.clone())).collect();
                let signals = AttentionSignals::from_events(&events, &authors);
                let weights = store.active_weights()?;
                rank(&snaps, &signals, &weights.weights, now)
            }
        };
        let ranked: Vec<RankedThread> =
            ranked.into_iter().filter(|r| tagged(&r.summary, args.tag.as_deref())).collect();
        return print_ranked(&ranked, args.format);
    }

    let threads = match select_transport(&args.target)? {
        Transport::Rpc(sock) => {
            run_with_rpc(&sock, |svc| async move { rpc_list_threads(&svc, board_id.as_ref(), filter).await })?
        }
        Transport::Direct(db) => DiviningStore::open(&db)?.list_threads(board_id.as_ref(), filter)?,
    };
    let threads: Vec<ThreadSummary> = threads.into_iter().filter(|t| tagged(t, args.tag.as_deref())).collect();
    print_summaries(&threads, args.format)
}

/// Returns whether `thread` carries `tag`, or `true` when no tag is asked for.
fn tagged(thread: &ThreadSummary, tag: Option<&str>) -> bool {
    tag.is_none_or(|tag| thread.tags.iter().any(|has| has == tag))
}

fn handle_tag(args: &TagArgs) -> Result<ExitCode> {
    let tid = ThreadId::parse(&args.thread_id)?;
    let summary = match select_transport(&args.target)? {
        Transport::Rpc(sock) => {
            run_with_rpc(&sock, |svc| async move { rpc_set_tags(&svc, &tid, &args.author, &args.tags).await })?
        }
        Transport::Direct(db) => DiviningStore::open(&db)?.set_tags(&tid, &args.author, &args.tags)?,
    };
    writeln!(io::stdout().lock(), "{} {}", summary.id, hashtags(&summary.tags))?;
    Ok(ExitCode::SUCCESS)
}

/// Returns `tags` as `#tag` words.
fn hashtags(tags: &[String]) -> String {
    tags.iter().map(|tag| format!("#{tag}")).collect::<Vec<_>>().join(" ")
}

fn handle_show(args: &ShowArgs) -> Result<ExitCode> {
    let tid = ThreadId::parse(&args.id)?;
    let detail = match select_transport(&args.target)? {
        Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_get_thread(&svc, &tid).await })?,
        Transport::Direct(db) => DiviningStore::open(&db)?
            .get_thread(&tid)?
            .ok_or_else(|| Error::Validation(format!("thread `{tid}` was not found")))?,
    };
    match args.format {
        OutputFormat::Json => print_json(&ThreadView::from_detail(&detail))?,
        OutputFormat::Text => {
            let mut out = io::stdout().lock();
            let s = &detail.summary;
            writeln!(out, "{} [{}|{}] ({}) {}", s.id, s.board_id, s.status.as_str(), s.urgency.as_str(), s.title)?;
            writeln!(out, "Author: {} ({})", s.author_id, s.author_role.as_str())?;
            if !s.tags.is_empty() {
                writeln!(out, "Tags: {}", hashtags(&s.tags))?;
            }
            if let Some(parent) = &s.parent_ref {
                writeln!(out, "Ref: {parent}")?;
            }
            if !s.body.trim().is_empty() {
                writeln!(out, "Body: {}", s.body.trim())?;
            }
            for att in &detail.attachments {
                if let Ok(AttachmentPayload::FileRequest { files }) = att.decode_payload() {
                    writeln!(out, "Attachment {} ({}):", att.id, att.kind.as_str())?;
                    for file in files {
                        writeln!(out, "  {}: {}", file.path, file.reason)?;
                        let diff = file.change.as_ref().map_or_else(
                            || vec!["carries no content, so an approval writes nothing".to_owned()],
                            FileChange::diff,
                        );
                        for line in diff {
                            writeln!(out, "    {line}")?;
                        }
                    }
                } else {
                    writeln!(out, "Attachment {} ({}): {}", att.id, att.kind.as_str(), att.payload_json)?;
                }
                if let Some(v) = &att.verdict {
                    let choice = v.choice.as_deref().unwrap_or("");
                    writeln!(out, "  Verdict: {} {choice} by {} ({})", v.verdict.as_str(), v.actor_id, v.note)?;
                }
            }
            for msg in &detail.messages {
                writeln!(out, "Reply {} by {}: {}", msg.id, msg.author_id, msg.body)?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn handle_reply(args: &ReplyArgs) -> Result<ExitCode> {
    let req = NewReply {
        id: None,
        thread_id: ThreadId::parse(&args.thread_id)?,
        parent_message_id: args.parent.as_deref().map(egregore_contracts::ids::MessageId::parse).transpose()?,
        author_id: args.author.clone(),
        author_role: args.role.into(),
        body: args.body.clone(),
        created_at: now_epoch_secs(),
    };
    let msg = match select_transport(&args.target)? {
        Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_reply(&svc, &req).await })?,
        Transport::Direct(db) => DiviningStore::open(&db)?.add_reply(&req)?.0,
    };
    writeln!(io::stdout().lock(), "{}", msg.id)?;
    Ok(ExitCode::SUCCESS)
}

fn handle_verdict(args: &VerdictArgs) -> Result<ExitCode> {
    let req = NewVerdict {
        attachment_id: AttachmentId::parse(&args.attachment_id)?,
        actor_id: args.actor.clone(),
        actor_role: args.role.into(),
        verdict: args.verdict.into(),
        choice: args.choice.clone(),
        note: args.note.clone(),
        message_id: None,
        resolved_at: now_epoch_secs(),
    };
    let resolved = match select_transport(&args.target)? {
        Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_submit_verdict(&svc, &req).await })?,
        Transport::Direct(db) => DiviningStore::open(&db)?.submit_verdict(&req)?,
    };
    writeln!(
        io::stdout().lock(),
        "Recorded {} on {} (seq {}).",
        resolved.verdict.as_str(),
        resolved.attachment_id,
        resolved.seq
    )?;
    Ok(ExitCode::SUCCESS)
}

fn handle_record(args: &RecordArgs) -> Result<ExitCode> {
    let now = now_epoch_secs();
    let req = NewThread {
        tags: Vec::new(),
        id: None,
        board_id: BoardId::parse(&args.board)?,
        author_id: "aeon".to_owned(),
        author_role: AuthorRole::Aeon,
        title: args.question.clone(),
        body: args.context.clone(),
        urgency: Urgency::Normal,
        parent_ref: args.parent_ref.clone(),
        attachments: vec![NewAttachment {
            id: None,
            payload: AttachmentPayload::Note { text: args.answer.clone(), context: args.context.clone() },
        }],
        created_at: now,
    };
    let detail = match select_transport(&args.target)? {
        Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move {
            let posted = rpc_post_thread(&svc, &req).await?;
            if let Some(att) = posted.attachments.first() {
                rpc_submit_verdict(
                    &svc,
                    &NewVerdict {
                        attachment_id: att.id.clone(),
                        actor_id: operator_name(),
                        actor_role: AuthorRole::Operator,
                        verdict: VerdictKind::Ack,
                        choice: None,
                        note: args.answer.clone(),
                        message_id: None,
                        resolved_at: now,
                    },
                )
                .await?;
            }
            rpc_get_thread(&svc, &posted.summary.id).await
        })?,
        Transport::Direct(db) => {
            let store = DiviningStore::open(&db)?;
            let posted = store.post_thread(&req)?;
            if let Some(att) = posted.attachments.first() {
                store.submit_verdict(&NewVerdict {
                    attachment_id: att.id.clone(),
                    actor_id: operator_name(),
                    actor_role: AuthorRole::Operator,
                    verdict: VerdictKind::Ack,
                    choice: None,
                    note: args.answer.clone(),
                    message_id: None,
                    resolved_at: now,
                })?;
            }
            store
                .get_thread(&posted.summary.id)?
                .ok_or_else(|| Error::Database("recorded thread disappeared".to_owned()))?
        }
    };
    writeln!(io::stdout().lock(), "{}", detail.summary.id)?;
    Ok(ExitCode::SUCCESS)
}

fn handle_search(args: &SearchArgs) -> Result<ExitCode> {
    let threads = match select_transport(&args.target)? {
        Transport::Rpc(sock) => {
            run_with_rpc(&sock, |svc| async move { rpc_search_threads(&svc, &args.query, args.limit).await })?
        }
        Transport::Direct(db) => DiviningStore::open(&db)?.search_threads(&args.query, args.limit)?,
    };
    print_summaries(&threads, args.format)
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
        "Migrated {} decisions ({} skipped), {} notifications, {} cursors, {} spec reviews ({} skipped).",
        report.decisions_migrated,
        report.decisions_skipped,
        report.notifications_migrated,
        report.cursors_migrated,
        report.spec_reviews_migrated,
        report.spec_reviews_skipped,
    )?;
    Ok(ExitCode::SUCCESS)
}

fn print_summaries(threads: &[ThreadSummary], format: OutputFormat) -> Result<ExitCode> {
    match format {
        OutputFormat::Json => {
            let views: Vec<SummaryView> = threads.iter().map(SummaryView::from_summary).collect();
            print_json(&views)?;
        }
        OutputFormat::Text => {
            let mut out = io::stdout().lock();
            if threads.is_empty() {
                writeln!(out, "No threads.")?;
            }
            for t in threads {
                writeln!(
                    out,
                    "{} [{}|{}] ({}) {} (replies={}, open_att={}) {}",
                    t.id,
                    t.board_id,
                    t.status.as_str(),
                    t.urgency.as_str(),
                    t.title,
                    t.reply_count,
                    t.unresolved_attachments,
                    hashtags(&t.tags)
                )?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn print_ranked(ranked: &[RankedThread], format: OutputFormat) -> Result<ExitCode> {
    match format {
        OutputFormat::Json => {
            let views: Vec<RankedView> = ranked
                .iter()
                .map(|r| RankedView {
                    thread: SummaryView::from_summary(&r.summary),
                    score: r.score,
                    reasons: r.reasons.clone(),
                })
                .collect();
            print_json(&views)?;
        }
        OutputFormat::Text => {
            let mut out = io::stdout().lock();
            if ranked.is_empty() {
                writeln!(out, "No threads.")?;
            }
            for r in ranked {
                writeln!(
                    out,
                    "{} [{:.1}] [{}|{}] {}",
                    r.summary.id,
                    r.score,
                    r.summary.board_id,
                    r.summary.status.as_str(),
                    r.summary.title
                )?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn print_json(value: &impl Serialize) -> Result<()> {
    let encoded = serde_json::to_string(value).map_err(|err| Error::Validation(err.to_string()))?;
    writeln!(io::stdout().lock(), "{encoded}")?;
    Ok(())
}

#[derive(Serialize)]
struct SummaryView {
    id: String,
    board_id: String,
    author_id: String,
    author_role: &'static str,
    title: String,
    body: String,
    status: &'static str,
    urgency: &'static str,
    parent_ref: Option<String>,
    reply_count: u32,
    unresolved_attachments: u32,
    tags: Vec<String>,
}

impl SummaryView {
    fn from_summary(s: &ThreadSummary) -> Self {
        Self {
            id: s.id.to_string(),
            board_id: s.board_id.to_string(),
            author_id: s.author_id.clone(),
            author_role: s.author_role.as_str(),
            title: s.title.clone(),
            body: s.body.clone(),
            status: s.status.as_str(),
            urgency: s.urgency.as_str(),
            parent_ref: s.parent_ref.clone(),
            reply_count: s.reply_count,
            unresolved_attachments: s.unresolved_attachments,
            tags: s.tags.clone(),
        }
    }
}

#[derive(Serialize)]
struct RankedView {
    thread: SummaryView,
    score: f64,
    reasons: Vec<String>,
}

#[derive(Serialize)]
struct ThreadView {
    summary: SummaryView,
    messages: Vec<MessageView>,
    attachments: Vec<AttachmentView>,
}

impl ThreadView {
    fn from_detail(d: &ThreadDetail) -> Self {
        Self {
            summary: SummaryView::from_summary(&d.summary),
            messages: d
                .messages
                .iter()
                .map(|m| MessageView {
                    id: m.id.to_string(),
                    author_id: m.author_id.clone(),
                    body: m.body.clone(),
                    created_at: m.created_at,
                })
                .collect(),
            attachments: d
                .attachments
                .iter()
                .map(|a| AttachmentView {
                    id: a.id.to_string(),
                    kind: a.kind.as_str(),
                    payload_json: a.payload_json.clone(),
                    verdict: a.verdict.as_ref().map(|v| v.verdict.as_str().to_owned()),
                    choice: a.verdict.as_ref().and_then(|v| v.choice.clone()),
                    note: a.verdict.as_ref().map(|v| v.note.clone()),
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
struct MessageView {
    id: String,
    author_id: String,
    body: String,
    created_at: u64,
}

#[derive(Serialize)]
struct AttachmentView {
    id: String,
    kind: &'static str,
    payload_json: String,
    verdict: Option<String>,
    choice: Option<String>,
    note: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::fs;

    use egregore_divining_domain::FileChange;

    use super::requested_files;

    #[test]
    fn a_file_request_carries_the_worktree_file_and_the_whole_proposed_file() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-board-file-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(dir.join("wt/.github")).expect("worktree");
        fs::write(dir.join("wt/.github/ci.yml"), "on: push\n").expect("current");
        fs::write(dir.join("ci.yml"), "on: [push, pull_request]\n").expect("proposed");
        fs::write(dir.join("lint.toml"), "deny = true\n").expect("proposed new");
        let proposed = |name: &str| dir.join(name).display().to_string();
        let triples =
            [".github/ci.yml", &proposed("ci.yml"), "run on PRs", "lint.toml", &proposed("lint.toml"), "new lint"]
                .map(str::to_owned);

        // Execute
        let files = requested_files(&triples, &dir.join("wt")).expect("files");

        // Assert
        let changes: Vec<(&str, Option<FileChange>)> =
            files.iter().map(|f| (f.path.as_str(), f.change.clone())).collect();
        assert_eq!(
            changes,
            [
                (
                    ".github/ci.yml",
                    Some(FileChange {
                        before: Some("on: push\n".to_owned()),
                        after: "on: [push, pull_request]\n".to_owned()
                    })
                ),
                ("lint.toml", Some(FileChange { before: None, after: "deny = true\n".to_owned() })),
            ]
        );
        drop(fs::remove_dir_all(&dir));
    }
}
