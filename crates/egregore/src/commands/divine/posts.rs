//! `egregore divine post` and `record`: what the aeon puts before the operator.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, ValueEnum};
use egregore_client::{rpc_get_thread, rpc_latest_spec, rpc_post_thread, rpc_submit_verdict};
use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::BoardId;
use egregore_contracts::operator_name;
use egregore_divining_domain::{
    AttachmentId, AttachmentPayload, AuthorRole, NewAttachment, NewThread, NewVerdict, ParentKind, ParentRef,
    SpecRecord, Urgency, VerdictKind,
};
use egregore_divining_store::DiviningStore;
use egregore_factory_rules::ports::IssueId;

use super::views::print_thread;
use super::{CliRole, CommonTarget, Transport, run_with_rpc, select_transport};
use crate::OutputFormat;
use crate::commands::spec::ProjectLinks;
use crate::divining_adapter::{SpecSender, spec_thread};
use crate::wiring::{manifest_defaults, now_epoch_secs};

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
enum CliParentKind {
    Issue,
    PullRequest,
}

impl From<CliParentKind> for ParentKind {
    fn from(value: CliParentKind) -> Self {
        match value {
            CliParentKind::Issue => Self::Issue,
            CliParentKind::PullRequest => Self::PullRequest,
        }
    }
}

#[derive(Args)]
pub(crate) struct PostArgs {
    /// Board slug (defaults to `general`).
    #[arg(long, default_value = "general")]
    board: String,
    /// Thread title (defaults to `--question`).
    #[arg(long)]
    title: Option<String>,
    /// Thread body text.
    #[arg(long, default_value = "")]
    body: String,
    /// Author identifier. An agent's own socket ignores this and posts as the agent.
    #[arg(long, default_value_t = operator_name())]
    author: String,
    /// Author role. An agent's own socket ignores this too.
    #[arg(long, value_enum, default_value_t = CliRole::Operator)]
    role: CliRole,
    /// Urgency level.
    #[arg(long, value_enum, default_value_t = CliUrgency::Normal)]
    urgency: CliUrgency,
    /// Optional parent reference (for example, `owner/repo#42`).
    #[arg(long)]
    parent_ref: Option<String>,
    /// What `--parent-ref` names. On GitLab an issue and a pull request can have the same number.
    #[arg(long, value_enum, requires = "parent_ref", conflicts_with = "for_question")]
    parent_kind: Option<CliParentKind>,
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
    /// The servitor's question this poll puts before the operator (for example, `q-3`). The verdict answers it.
    #[arg(long = "for", value_name = "QUESTION_ID", requires = "question", conflicts_with = "parent_ref")]
    for_question: Option<String>,
    /// Send the issue's submitted spec to the operator, who then approves or denies it in your place.
    #[arg(long, num_args = 2, value_names = ["ISSUE", "WHY"], conflicts_with_all = ["question", "title", "body", "context"])]
    spec: Vec<String>,
    /// Checkout of the project `--spec` belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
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
    /// Optional parent reference (for example, `owner/repo#42`).
    #[arg(long)]
    parent_ref: Option<String>,
    /// What `--parent-ref` names. On GitLab an issue and a pull request can have the same number.
    #[arg(long, value_enum, requires = "parent_ref")]
    parent_kind: Option<CliParentKind>,
    #[command(flatten)]
    target: CommonTarget,
}

pub(super) fn handle_post(args: &PostArgs) -> Result<ExitCode> {
    let now = now_epoch_secs();
    let request = match args.spec.as_slice() {
        [issue, why] => {
            let spec = submitted_spec(&args.repo_path, issue, &args.target)?;
            spec_thread(&spec, why, SpecSender { id: args.author.clone(), role: args.role.into() }, now)?
        }
        _ => thread_from(args, now)?,
    };
    post(&request, &args.target, args.format)
}

/// Posts `request` and prints the new thread, or its identifier alone as text.
pub(super) fn post(request: &NewThread, target: &CommonTarget, format: OutputFormat) -> Result<ExitCode> {
    let detail = match select_transport(target)? {
        Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_post_thread(&svc, request).await })?,
        Transport::Direct(db) => DiviningStore::open(&db)?.post_thread(request)?,
    };
    match format {
        OutputFormat::Json => print_thread(&detail, format)?,
        OutputFormat::Text => writeln!(io::stdout().lock(), "{}", detail.summary.id)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn submitted_spec(repo_path: &Path, issue: &str, target: &CommonTarget) -> Result<SpecRecord> {
    let ProjectLinks { repo, config } = ProjectLinks::read(repo_path, &manifest_defaults(None)?)?;
    let issue = IssueId::parse_for_tracker(issue, config.tracker.kind)?;
    let (repo_name, issue_name) = (repo.to_string(), issue.to_string());
    let latest = match select_transport(target)? {
        Transport::Rpc(sock) => {
            run_with_rpc(&sock, |svc| async move { rpc_latest_spec(&svc, &repo_name, &issue_name, None).await })?
        }
        Transport::Direct(db) => DiviningStore::open(&db)?.latest_spec(&repo_name, &issue_name, None)?,
    };
    latest.ok_or_else(|| Error::Validation(format!("{repo} {issue} has no submitted spec")))
}

fn parent_from(name: Option<&String>, kind: Option<CliParentKind>) -> Option<ParentRef> {
    name.map(|name| ParentRef { name: name.clone(), kind: kind.map(Into::into) })
}

fn thread_from(args: &PostArgs, now: u64) -> Result<NewThread> {
    let payload = attachment_for(args);
    let title = args.title.as_deref().or(args.question.as_deref());
    let title = title.unwrap_or(if payload.is_some() { "Note" } else { "" });
    let body = if args.body.trim().is_empty() { &args.context } else { &args.body };
    Ok(NewThread {
        tags: args.tags.clone(),
        id: None,
        board_id: BoardId::parse(&args.board)?,
        author_id: args.author.clone(),
        author_role: args.role.into(),
        title: title.trim().to_owned(),
        body: body.clone(),
        urgency: args.urgency.into(),
        parent_ref: parent_from(args.for_question.as_ref().or(args.parent_ref.as_ref()), args.parent_kind),
        attachments: payload.map(|payload| NewAttachment { id: None, payload }).into_iter().collect(),
        created_at: now,
    })
}

/// Returns the poll or note `args` describes, or `None` for a thread that asks nothing of the operator.
fn attachment_for(args: &PostArgs) -> Option<AttachmentPayload> {
    if let Some(question) = &args.question {
        return Some(AttachmentPayload::Poll {
            question: question.clone(),
            why_now: args.why.clone(),
            options: args.options.clone(),
            recommendation: args.recommendation.clone(),
        });
    }
    if args.context.trim().is_empty() && args.body.trim().is_empty() {
        return None;
    }
    let title = args.title.as_deref().unwrap_or("Note");
    let text = if args.body.trim().is_empty() { title } else { &args.body };
    Some(AttachmentPayload::Note { text: text.to_owned(), context: args.context.clone() })
}

pub(super) fn handle_record(args: &RecordArgs) -> Result<ExitCode> {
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
        parent_ref: parent_from(args.parent_ref.as_ref(), args.parent_kind),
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
                rpc_submit_verdict(&svc, &operator_ack(att.id.clone(), &args.answer, now)).await?;
            }
            rpc_get_thread(&svc, &posted.summary.id).await
        })?,
        Transport::Direct(db) => {
            let store = DiviningStore::open(&db)?;
            let posted = store.post_thread(&req)?;
            if let Some(att) = posted.attachments.first() {
                store.submit_verdict(&operator_ack(att.id.clone(), &args.answer, now))?;
            }
            store
                .get_thread(&posted.summary.id)?
                .ok_or_else(|| Error::Database("recorded thread disappeared".to_owned()))?
        }
    };
    writeln!(io::stdout().lock(), "{}", detail.summary.id)?;
    Ok(ExitCode::SUCCESS)
}

/// Returns the operator's acknowledgement of the note that records a settled outcome.
fn operator_ack(attachment_id: AttachmentId, answer: &str, now: u64) -> NewVerdict {
    NewVerdict { note: answer.to_owned(), ..NewVerdict::by_operator(attachment_id, VerdictKind::Ack, now) }
}
