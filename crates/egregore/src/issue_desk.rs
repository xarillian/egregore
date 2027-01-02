//! Runs a servitor's issue commands in the daemon. A servitor's sandbox hides `egregore.db`, so `spec submit` and `issue
//! resolve` go through its board socket to an `IssueDesk`, which takes them only for the issue the daemon launched the
//! servitor for. The sandbox hides the database from the `stop` hook too, so the hook asks the desk whether the daemon
//! asked its servitor to stop. `reviews` runs the commands on the reviews of a change.

mod reviews;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use capnp::capability::Rc;
use egregore_contracts::{MODEL_LABEL, TerminalInfo, WORKTREE_LABEL, divining_capnp as dc, factory_capnp::issue_desk};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::adversarial_review::{FindingAnswer, FindingId};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::stall::{LabelledAgent, Work};
use egregore_factory_rules::daemon_log::DaemonLog;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{AgentStage, IssueId, LedgerStore as _, RepoId, WorktreeManager as _};
use egregore_factory_workflows::change_review::PullRequestReviews;
use egregore_swarm_runtime::git::{current_branch, origin_url};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use egregore_swarm_server::TerminalLister;

use crate::board_follow::{list_terminals, terminal_of};
use crate::issue_command::{IssueCheckout, IssueRequest};
use crate::live_machine::Live;
use crate::off_thread::off_thread;
use crate::rpc::{ANSWER_WITHIN, ask_desk, call_if_live_within, refused_flag};

pub(crate) use reviews::{ReviewCall, ask_reviews_for_pull_request};

/// How long the `stop` hook waits to hear whether its servitor was asked to stop.
const STOP_ASKED_WITHIN: Duration = Duration::from_secs(5);

/// What every servitor's desk works with: the daemon's database, config, terminals, and log.
pub(crate) struct IssueDesks {
    db_path: PathBuf,
    machine: Live<DaemonConfig>,
    list_terminals: TerminalLister,
    log: Arc<dyn DaemonLog + Send + Sync>,
}

impl IssueDesks {
    pub(crate) fn new(
        db_path: PathBuf,
        machine: Live<DaemonConfig>,
        list_terminals: TerminalLister,
        log: Arc<dyn DaemonLog + Send + Sync>,
    ) -> Self {
        Self { db_path, machine, list_terminals, log }
    }

    /// Returns the desk of the servitor in terminal `agent`.
    pub(crate) fn desk_for(self: &Arc<Self>, agent: &str) -> issue_desk::Client {
        capnp_rpc::new_client(IssueDeskServer { agent: agent.to_owned(), desks: Arc::clone(self) })
    }

    /// Returns whether the servitor in terminal `agent` has an open stop request.
    fn stop_asked(&self, agent: &str) -> Result<bool> {
        let requests = SqliteLedger::open(&self.db_path)?.stop_requests()?;
        Ok(requests.iter().any(|request| request.is_open() && request.names(agent)))
    }

    /// Runs `request` on `asked` for the servitor `assignment` describes, and returns the issue as its tracker writes
    /// it.
    fn run(&self, assignment: &Assignment, asked: &AskedIssue, request: &IssueRequest) -> Result<String> {
        if assignment.agent.stage == AgentStage::Review {
            return Err(Error::Validation("a reviewer can only submit its report".to_owned()));
        }
        let machine = self.machine.current();
        let checkout = IssueCheckout::read(&assignment.worktree, &machine.defaults)?;
        let issue = assignment.authorize(&checkout, asked)?;
        let command = checkout.connect(issue, Some(&machine), &self.db_path)?;
        match request {
            IssueRequest::SubmitSpec(_) | IssueRequest::BlockSpec(_) => {
                request.run(&command, &*self.log, assignment.model.as_deref())?;
            }
            IssueRequest::Resolve(comment) => {
                command.resolve(&*self.log, &own_branch(&command.checkout, command.issue())?, comment)?;
            }
        }
        Ok(command.issue().to_string())
    }
}

/// Returns the branch of the worktree `checkout`, unless it belongs to other work than `issue`. A servitor can point its
/// worktree's HEAD at any branch, and the daemon removes the worktree on the branch a resolution names.
fn own_branch(checkout: &IssueCheckout, issue: &IssueId) -> Result<String> {
    let IssueCheckout { root, repo, config } = checkout;
    let branch = current_branch(root)?;
    let names_other = IssueId::from_issue_branch(&branch, config.tracker.kind).is_some_and(|named| named != *issue);
    let checkouts = LocalWorktreeManager.list_checkouts(root)?;
    if names_other || checkouts.iter().any(|checkout| checkout.path != *root && checkout.branch == branch) {
        return Err(Error::Validation(format!(
            "this worktree is on `{branch}`, which belongs to other work than {repo} {issue}. Check out its own branch \
             first"
        )));
    }
    Ok(branch)
}

/// The issue a servitor names, as it sent it.
struct AskedIssue {
    repo: String,
    issue: String,
}

impl AskedIssue {
    /// Names `issue` of the repository that the checkout at `repo_path` has as its `origin`.
    fn in_checkout(repo_path: &Path, issue: &str) -> Result<Self> {
        let repo = RepoId::from_remote_url(&origin_url(repo_path)?)?;
        Ok(Self { repo: repo.to_string(), issue: issue.to_owned() })
    }

    fn read(repo: capnp::text::Reader<'_>, issue: capnp::text::Reader<'_>) -> capnp::Result<Self> {
        Ok(Self { repo: repo.to_string()?, issue: issue.to_string()? })
    }
}

/// What the daemon launched a servitor for, from the labels it set on the servitor's terminal. A servitor has no Herdr,
/// so it cannot change them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Assignment {
    pub(crate) agent: LabelledAgent,
    pub(crate) worktree: PathBuf,
    /// `None` for a terminal without the label.
    model: Option<String>,
}

impl Assignment {
    /// Finds the assignment of the servitor in terminal `agent`.
    pub(crate) fn find(agent: &str, terminals: &[TerminalInfo]) -> Result<Self> {
        let terminal = terminal_of(terminals, agent)?;
        let (Some(labelled), Some(worktree)) = (LabelledAgent::read(terminal), terminal.labels.get(WORKTREE_LABEL))
        else {
            return Err(Error::Config(format!(
                "{agent}'s terminal lacks the labels that name its issue and worktree, so the daemon cannot tell which \
                 issue it was launched for"
            )));
        };
        let model = terminal.labels.get(MODEL_LABEL).cloned();
        Ok(Self { agent: labelled, worktree: PathBuf::from(worktree), model })
    }

    /// Returns the checkout that leads to the project's `.agents/`. The copy of a reviewer lacks an untracked one, so the
    /// project's entry in `machine` names its checkout.
    pub(crate) fn project_checkout<'a>(&'a self, machine: &'a DaemonConfig) -> Result<&'a Path> {
        match self.agent.stage {
            AgentStage::Review => Ok(&machine.known_project(&self.agent.repo.to_string())?.path),
            AgentStage::Spec | AgentStage::Implement | AgentStage::Repair => Ok(&self.worktree),
        }
    }

    /// Returns the issue `asked` names when it is the one this servitor was launched for.
    fn authorize(&self, checkout: &IssueCheckout, asked: &AskedIssue) -> Result<IssueId> {
        let LabelledAgent { repo, work, .. } = &self.agent;
        if checkout.repo != *repo {
            return Err(Error::Validation(format!(
                "this servitor was launched for {repo} {work}, but its worktree belongs to {}",
                checkout.repo
            )));
        }
        let parsed = checkout.parse_issue(&asked.issue);
        let named = parsed.as_ref().map_or_else(|_| asked.issue.trim().to_owned(), ToString::to_string);
        if asked.repo != repo.to_string() || *work != Work::Issue(named.clone()) {
            return Err(Error::Validation(format!(
                "this servitor was launched for {repo} {work}, not {} {named}",
                asked.repo
            )));
        }
        parsed
    }
}

struct IssueDeskServer {
    agent: String,
    desks: Arc<IssueDesks>,
}

impl IssueDeskServer {
    async fn assignment(&self) -> Result<Assignment> {
        Assignment::find(&self.agent, &list_terminals(&self.desks.list_terminals).await?)
    }

    async fn answer(&self, asked: AskedIssue, request: IssueRequest) -> capnp::Result<String> {
        let assignment = self.assignment().await?;
        let desks = Arc::clone(&self.desks);
        Ok(off_thread(move || desks.run(&assignment, &asked, &request)).await?)
    }
}

impl issue_desk::Server for IssueDeskServer {
    async fn stop_asked(
        self: Rc<Self>,
        _params: issue_desk::StopAskedParams,
        mut results: issue_desk::StopAskedResults,
    ) -> capnp::Result<()> {
        let (desks, agent) = (Arc::clone(&self.desks), self.agent.clone());
        results.get().set_asked(off_thread(move || desks.stop_asked(&agent)).await?);
        Ok(())
    }

    async fn submit_spec(
        self: Rc<Self>,
        params: issue_desk::SubmitSpecParams,
        mut results: issue_desk::SubmitSpecResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let asked = AskedIssue::read(p.get_repo()?, p.get_issue()?)?;
        let issue = self.answer(asked, IssueRequest::SubmitSpec(p.get_spec()?.to_string()?)).await?;
        results.get().set_issue(issue);
        Ok(())
    }

    async fn block_spec(
        self: Rc<Self>,
        params: issue_desk::BlockSpecParams,
        mut results: issue_desk::BlockSpecResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let asked = AskedIssue::read(p.get_repo()?, p.get_issue()?)?;
        let issue = self.answer(asked, IssueRequest::BlockSpec(p.get_reason()?.to_string()?)).await?;
        results.get().set_issue(issue);
        Ok(())
    }

    async fn resolve_issue(
        self: Rc<Self>,
        params: issue_desk::ResolveIssueParams,
        mut results: issue_desk::ResolveIssueResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let asked = AskedIssue::read(p.get_repo()?, p.get_issue()?)?;
        let issue = self.answer(asked, IssueRequest::Resolve(p.get_comment()?.to_string()?)).await?;
        results.get().set_issue(issue);
        Ok(())
    }

    async fn request_review(
        self: Rc<Self>,
        params: issue_desk::RequestReviewParams,
        mut results: issue_desk::RequestReviewResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let asked = AskedIssue::read(p.get_repo()?, p.get_issue()?)?;
        results.get().set_told(self.review(asked, ReviewCall::Request).await?);
        Ok(())
    }

    async fn submit_review(
        self: Rc<Self>,
        params: issue_desk::SubmitReviewParams,
        mut results: issue_desk::SubmitReviewResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let asked = AskedIssue::read(p.get_repo()?, p.get_issue()?)?;
        let report =
            p.get_has_report().then(|| p.get_report()).transpose()?.map(|text| text.to_string()).transpose()?;
        results.get().set_told(self.review(asked, ReviewCall::Submit { report }).await?);
        Ok(())
    }

    async fn answer_finding(
        self: Rc<Self>,
        params: issue_desk::AnswerFindingParams,
        mut results: issue_desk::AnswerFindingResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let asked = AskedIssue::read(p.get_repo()?, p.get_issue()?)?;
        let finding = FindingId::parse(p.get_finding()?.to_str()?)?;
        let answer = if p.get_has_reason() {
            FindingAnswer::Declined { reason: p.get_reason()?.to_string()? }
        } else {
            FindingAnswer::ActedOn
        };
        results.get().set_told(self.review(asked, ReviewCall::Answer { finding, answer }).await?);
        Ok(())
    }

    async fn review_state(
        self: Rc<Self>,
        params: issue_desk::ReviewStateParams,
        mut results: issue_desk::ReviewStateResults,
    ) -> capnp::Result<()> {
        let repo = params.get()?.get_repo()?.to_string()?;
        match self.reviews_for_pull_request(repo).await? {
            PullRequestReviews::Open { missing } => results.get().set_missing(missing),
            PullRequestReviews::Ended { section } => results.get().set_section(section.as_deref().unwrap_or("")),
        }
        Ok(())
    }
}

/// Asks the daemon at `socket` whether it asked the agent the socket belongs to to stop. Without a daemon, it did not.
///
/// # Errors
///
/// Returns [`Error::Config`] when the daemon gives no answer in time, and the daemon's own error when it fails.
pub(crate) fn ask_stop_asked(socket: &Path) -> Result<bool> {
    let answered = call_if_live_within(socket, STOP_ASKED_WITHIN, async |service: dc::divining_service::Client| {
        Ok(stop_asked(&service).await?)
    })?;
    Ok(answered == Some(true))
}

async fn stop_asked(service: &dc::divining_service::Client) -> capnp::Result<bool> {
    // The daemon asks only servitors to stop.
    let Some(desk) = desk_of_servitor(service).await? else { return Ok(false) };
    Ok(desk.stop_asked_request().send().promise.await?.get()?.get_asked())
}

/// Returns the issue desk of the agent behind `service`, or `None` for an agent that is no servitor: the daemon refuses it
/// one.
async fn desk_of_servitor(service: &dc::divining_service::Client) -> capnp::Result<Option<issue_desk::Client>> {
    match service.issue_desk_request().send().promise.await {
        Ok(response) => Ok(Some(response.get()?.get_desk()?)),
        Err(refused) if refused.kind == capnp::ErrorKind::Failed => Ok(None),
        Err(err) => Err(err),
    }
}

/// Asks the daemon at `socket` to run `request` on `issue` of the checkout at `repo_path`, and returns the issue as its
/// tracker writes it. Opens no database: the daemon chooses it, so a `ledger` is refused.
///
/// # Errors
///
/// Returns [`Error::Validation`] for a `ledger`, [`Error::Config`] when no daemon answers, and the daemon's own error
/// when it refuses or fails.
pub(crate) fn ask_daemon(
    socket: &Path,
    repo_path: &Path,
    issue: &str,
    ledger: Option<&Path>,
    request: &IssueRequest,
) -> Result<String> {
    if ledger.is_some() {
        return Err(refused_flag("--ledger", "the database"));
    }
    ask_within(ANSWER_WITHIN, socket, &AskedIssue::in_checkout(repo_path, issue)?, request)
}

fn ask_within(limit: Duration, socket: &Path, asked: &AskedIssue, request: &IssueRequest) -> Result<String> {
    let unanswered = "The command may still have taken effect, so check the issue before running it again";
    ask_desk(socket, limit, unanswered, async |service| send(&service, asked, request).await)
}

async fn send(
    service: &dc::divining_service::Client,
    asked: &AskedIssue,
    request: &IssueRequest,
) -> capnp::Result<String> {
    let desk = service.issue_desk_request().send().promise.await?.get()?.get_desk()?;
    let AskedIssue { repo, issue } = asked;
    match request {
        IssueRequest::SubmitSpec(spec) => {
            let mut call = desk.submit_spec_request();
            call.get().set_repo(repo);
            call.get().set_issue(issue);
            call.get().set_spec(spec);
            Ok(call.send().promise.await?.get()?.get_issue()?.to_string()?)
        }
        IssueRequest::BlockSpec(reason) => {
            let mut call = desk.block_spec_request();
            call.get().set_repo(repo);
            call.get().set_issue(issue);
            call.get().set_reason(reason);
            Ok(call.send().promise.await?.get()?.get_issue()?.to_string()?)
        }
        IssueRequest::Resolve(comment) => {
            let mut call = desk.resolve_issue_request();
            call.get().set_repo(repo);
            call.get().set_issue(issue);
            call.get().set_comment(comment);
            Ok(call.send().promise.await?.get()?.get_issue()?.to_string()?)
        }
    }
}

#[cfg(test)]
mod tests;
