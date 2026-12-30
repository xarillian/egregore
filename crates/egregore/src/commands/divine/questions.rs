//! `egregore divine ask`, and the questions `list`, `show`, and `reply` reach.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;
use egregore_client::{rpc_answer_question, rpc_ask, rpc_questions};
use egregore_contracts::error::{Error, Result};
use egregore_contracts::operator_name;
use egregore_divining_domain::{Answer, NewQuestion, QUESTION_ID_PREFIX, Question};
use egregore_divining_store::DiviningStore;
use egregore_factory_rules::ports::IssueId;
use egregore_swarm_runtime::git::current_branch;

use super::{CommonTarget, Transport, run_with_rpc, select_transport};
use crate::commands::spec::ProjectLinks;
use crate::wiring::{manifest_defaults, now_epoch_secs};

#[derive(Args)]
pub(crate) struct AskArgs {
    /// The question, with the choices you see.
    question: String,
    /// What you cannot do without the answer.
    #[arg(long)]
    why: String,
    /// Checkout of the project the question is about.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    #[command(flatten)]
    target: CommonTarget,
}

pub(super) fn handle_ask(args: &AskArgs) -> Result<ExitCode> {
    let project = ProjectLinks::read(&args.repo_path, &manifest_defaults(None)?)?;
    let issue = IssueId::from_issue_branch(&current_branch(&args.repo_path)?, project.config.tracker.kind);
    let asked = NewQuestion {
        at: now_epoch_secs(),
        agent: operator_name(),
        repo: project.repo.to_string(),
        issue: issue.map_or_else(String::new, |issue| issue.to_string()),
        question: args.question.clone(),
        why: args.why.clone(),
    };
    let question = match select_transport(&args.target)? {
        Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_ask(&svc, &asked).await })?,
        Transport::Direct(db) => DiviningStore::open(&db)?.ask(&asked)?,
    };
    writeln!(io::stdout().lock(), "{}", question.id)?;
    Ok(ExitCode::SUCCESS)
}

pub(super) fn is_question(id: &str) -> bool {
    id.starts_with(QUESTION_ID_PREFIX)
}

pub(super) fn answer(id: &str, by: &str, text: &str, target: &CommonTarget) -> Result<ExitCode> {
    let answer = Answer { text: text.to_owned(), by: by.to_owned(), at: now_epoch_secs() };
    let answered = match select_transport(target)? {
        Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_answer_question(&svc, id, &answer).await })?,
        Transport::Direct(db) => DiviningStore::open(&db)?.answer_question(id, &answer.by, &answer.text, answer.at)?,
    };
    writeln!(io::stdout().lock(), "Answered {} from {}.", answered.id, answered.agent)?;
    Ok(ExitCode::SUCCESS)
}

pub(super) fn all(target: &CommonTarget) -> Result<Vec<Question>> {
    match select_transport(target)? {
        Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_questions(&svc).await }),
        Transport::Direct(db) => DiviningStore::open(&db)?.questions(),
    }
}

pub(super) fn find(id: &str, target: &CommonTarget) -> Result<Question> {
    all(target)?
        .into_iter()
        .find(|question| question.id == id)
        .ok_or_else(|| Error::Validation(format!("question `{id}` was not found")))
}
