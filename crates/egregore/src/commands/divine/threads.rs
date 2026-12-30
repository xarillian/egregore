//! `list`, `show`, `search`, `reply`, `tag`, and `verdict` on board threads.

use std::io::{self, Write as _};
use std::process::ExitCode;

use clap::{Args, ValueEnum};
use egregore_client::{
    rpc_get_thread, rpc_list_threads, rpc_ranked_feed, rpc_reply, rpc_search_threads, rpc_set_tags, rpc_submit_verdict,
};
use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{BoardId, MessageId, ThreadId};
use egregore_contracts::operator_name;
use egregore_divining_domain::{
    AttachmentId, NewReply, NewVerdict, Question, ThreadFilter, ThreadSummary, VerdictKind,
};
use egregore_divining_rank::RankedThread;
use egregore_divining_server::compute_ranked_feed;
use egregore_divining_store::DiviningStore;

use super::views::{hashtags, print_listing, print_question, print_ranked, print_summaries, print_thread};
use super::{CliRole, CommonTarget, Transport, questions, run_with_rpc, select_transport};
use crate::OutputFormat;
use crate::wiring::now_epoch_secs;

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
    /// Include resolved and archived threads, and answered questions.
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
    /// Thread or question identifier.
    id: String,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[command(flatten)]
    target: CommonTarget,
}

#[derive(Args)]
pub(crate) struct ReplyArgs {
    /// Thread or question identifier. A reply to a question is its answer.
    id: String,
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

pub(super) fn handle_list(args: &ListArgs) -> Result<ExitCode> {
    let board_id = args.board.as_deref().map(BoardId::parse).transpose()?;
    let filter = if args.all { ThreadFilter::All } else { ThreadFilter::OpenOnly };
    let now = now_epoch_secs();

    if args.ranked > 0 {
        let ranked = match select_transport(&args.target)? {
            Transport::Rpc(sock) => {
                run_with_rpc(&sock, |svc| async move { rpc_ranked_feed(&svc, board_id.as_ref(), filter, now).await })?
            }
            Transport::Direct(db) => compute_ranked_feed(&DiviningStore::open(&db)?, board_id.as_ref(), filter, now)?,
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
    print_listing(&threads, &listed_questions(args)?, args.format)
}

/// Returns the questions a listing shows beside its threads. A board or a tag narrows it to threads.
fn listed_questions(args: &ListArgs) -> Result<Vec<Question>> {
    if args.board.is_some() || args.tag.is_some() {
        return Ok(Vec::new());
    }
    let mut questions = questions::all(&args.target)?;
    questions.retain(|question| args.all || question.answer.is_none());
    Ok(questions)
}

/// Returns whether `thread` carries `tag`, or `true` when no tag is asked for.
fn tagged(thread: &ThreadSummary, tag: Option<&str>) -> bool {
    tag.is_none_or(|tag| thread.tags.iter().any(|has| has == tag))
}

pub(super) fn handle_tag(args: &TagArgs) -> Result<ExitCode> {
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

pub(super) fn handle_show(args: &ShowArgs) -> Result<ExitCode> {
    if questions::is_question(&args.id) {
        return print_question(&questions::find(&args.id, &args.target)?, args.format);
    }
    let tid = ThreadId::parse(&args.id)?;
    let detail = match select_transport(&args.target)? {
        Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_get_thread(&svc, &tid).await })?,
        Transport::Direct(db) => DiviningStore::open(&db)?
            .get_thread(&tid)?
            .ok_or_else(|| Error::Validation(format!("thread `{tid}` was not found")))?,
    };
    print_thread(&detail, args.format)?;
    Ok(ExitCode::SUCCESS)
}

pub(super) fn handle_reply(args: &ReplyArgs) -> Result<ExitCode> {
    if questions::is_question(&args.id) {
        return questions::answer(&args.id, &args.author, &args.body, &args.target);
    }
    let req = NewReply {
        id: None,
        thread_id: ThreadId::parse(&args.id)?,
        parent_message_id: args.parent.as_deref().map(MessageId::parse).transpose()?,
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

pub(super) fn handle_verdict(args: &VerdictArgs) -> Result<ExitCode> {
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

pub(super) fn handle_search(args: &SearchArgs) -> Result<ExitCode> {
    let threads = match select_transport(&args.target)? {
        Transport::Rpc(sock) => {
            run_with_rpc(&sock, |svc| async move { rpc_search_threads(&svc, &args.query, args.limit).await })?
        }
        Transport::Direct(db) => DiviningStore::open(&db)?.search_threads(&args.query, args.limit)?,
    };
    print_summaries(&threads, args.format)
}
