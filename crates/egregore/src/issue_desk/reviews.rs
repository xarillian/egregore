//! Runs `egregore review` in the daemon, and tells `egregore pr open` whether the reviews of a change have ended.

use std::path::Path;
use std::sync::Arc;

use egregore_contracts::divining_capnp as dc;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::adversarial_review::{AgentModel, FindingAnswer, FindingId};
use egregore_factory_rules::daemon::stall::{LabelledAgent, Work};
use egregore_factory_rules::daemon_log::LedgerLog;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    AgentStage, BranchPullRequestState, CommittedChange, IssueId, WorktreeManager as _,
};
use egregore_factory_workflows::change_review::{PullRequestReviews, ReviewDesk};
use egregore_swarm_runtime::git::commit_of;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

use super::{AskedIssue, Assignment, IssueDeskServer, IssueDesks, desk_of_servitor, own_branch};
use crate::issue_command::IssueCheckout;
use crate::off_thread::off_thread;
use crate::rpc::{ANSWER_WITHIN, agent_socket, ask_desk, call_if_live_within};
use crate::wiring::{build_forge_with_machine, now_epoch_secs};

/// What an agent asks about the reviews of a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReviewCall {
    Request,
    /// Stores the report of a reviewer, which has no `report` text when it found nothing.
    Submit {
        report: Option<String>,
    },
    Answer {
        finding: FindingId,
        answer: FindingAnswer,
    },
}

impl ReviewCall {
    /// Checks that an agent at `stage` may make this call.
    fn require(&self, stage: AgentStage) -> Result<()> {
        let (allowed, who) = match self {
            Self::Request => (AgentStage::Implement, "only the implementing agent of an issue can request a review"),
            Self::Submit { .. } => (AgentStage::Review, "only the reviewer of a change can submit a report"),
            Self::Answer { .. } => {
                (AgentStage::Implement, "only the implementing agent of an issue can answer a finding")
            }
        };
        if stage == allowed { Ok(()) } else { Err(Error::Validation(who.to_owned())) }
    }

    /// Asks the daemon to run this on `issue` of the checkout at `repo_path`, and returns what it tells the agent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] outside an agent, [`Error::Config`] when no daemon answers, and the daemon's own error
    /// when it refuses or fails.
    pub(crate) fn perform(&self, repo_path: &Path, issue: &str) -> Result<String> {
        let socket = agent_socket().ok_or_else(|| {
            Error::Validation("`egregore review` works only in an agent that the daemon launched".to_owned())
        })?;
        let asked = AskedIssue::in_checkout(repo_path, issue)?;
        let unanswered = "The command may still have taken effect, so running it again can refuse";
        ask_desk(&socket, ANSWER_WITHIN, unanswered, async |service| self.send(&service, &asked).await)
    }

    async fn send(&self, service: &dc::divining_service::Client, asked: &AskedIssue) -> capnp::Result<String> {
        let desk = service.issue_desk_request().send().promise.await?.get()?.get_desk()?;
        let AskedIssue { repo, issue } = asked;
        match self {
            Self::Request => {
                let mut call = desk.request_review_request();
                call.get().set_repo(repo);
                call.get().set_issue(issue);
                Ok(call.send().promise.await?.get()?.get_told()?.to_string()?)
            }
            Self::Submit { report } => {
                let mut call = desk.submit_review_request();
                call.get().set_repo(repo);
                call.get().set_issue(issue);
                call.get().set_has_report(report.is_some());
                call.get().set_report(report.as_deref().unwrap_or(""));
                Ok(call.send().promise.await?.get()?.get_told()?.to_string()?)
            }
            Self::Answer { finding, answer } => {
                let mut call = desk.answer_finding_request();
                call.get().set_repo(repo);
                call.get().set_issue(issue);
                call.get().set_finding(finding.to_string());
                if let FindingAnswer::Declined { reason } = answer {
                    call.get().set_has_reason(true);
                    call.get().set_reason(reason);
                }
                Ok(call.send().promise.await?.get()?.get_told()?.to_string()?)
            }
        }
    }
}

impl IssueDeskServer {
    pub(super) async fn review(&self, asked: AskedIssue, call: ReviewCall) -> capnp::Result<String> {
        let assignment = self.assignment().await?;
        let desks = Arc::clone(&self.desks);
        Ok(off_thread(move || desks.review(&assignment, &asked, &call)).await?)
    }

    pub(super) async fn reviews_for_pull_request(&self, repo: String) -> capnp::Result<PullRequestReviews> {
        let assignment = self.assignment().await?;
        let desks = Arc::clone(&self.desks);
        Ok(off_thread(move || desks.reviews_for_pull_request(&assignment, &repo)).await?)
    }
}

impl IssueDesks {
    fn review(&self, assignment: &Assignment, asked: &AskedIssue, call: &ReviewCall) -> Result<String> {
        call.require(assignment.agent.stage)?;
        let machine = self.machine.current();
        let checkout = IssueCheckout::read(assignment.project_checkout(&machine)?, &machine.defaults)?;
        let issue = assignment.authorize(&checkout, asked)?;
        let now = now_epoch_secs();
        self.at_review_desk(&checkout, &issue, |desk| match call {
            ReviewCall::Request => desk.request(|| committed_change(assignment, &checkout, &issue), now),
            ReviewCall::Submit { report } => desk.submit(&assignment.agent.terminal, report.as_deref(), now),
            ReviewCall::Answer { finding, answer } => desk.answer(*finding, answer),
        })
    }

    /// Returns what the reviews mean for a pull request of the servitor in `repo`. Only the change of an implementing agent
    /// for its own issue has reviews.
    fn reviews_for_pull_request(&self, assignment: &Assignment, repo: &str) -> Result<PullRequestReviews> {
        let LabelledAgent { repo: own, stage, work, .. } = &assignment.agent;
        let issue = match (stage, work) {
            (AgentStage::Review, _) => {
                return Err(Error::Validation("a reviewer cannot open a pull request".to_owned()));
            }
            (AgentStage::Implement, Work::Issue(issue)) if repo.eq_ignore_ascii_case(&own.to_string()) => issue.clone(),
            (AgentStage::Spec | AgentStage::Implement | AgentStage::Repair, Work::Issue(_) | Work::PullRequest(_)) => {
                return Ok(PullRequestReviews::Ended { section: None });
            }
        };
        let machine = self.machine.current();
        let checkout = IssueCheckout::read(assignment.project_checkout(&machine)?, &machine.defaults)?;
        let issue = assignment.authorize(&checkout, &AskedIssue { repo: own.to_string(), issue })?;
        self.at_review_desk(&checkout, &issue, |desk| desk.for_pull_request())
    }

    fn at_review_desk<T>(
        &self,
        checkout: &IssueCheckout,
        issue: &IssueId,
        work: impl FnOnce(&ReviewDesk<'_>) -> Result<T>,
    ) -> Result<T> {
        let ledger = SqliteLedger::open(&self.db_path)?;
        let machine = self.machine.current();
        work(&ReviewDesk {
            repo: &checkout.repo,
            issue,
            ledger: &ledger,
            log: &LedgerLog::new(&ledger, &*self.log, now_epoch_secs()),
            settings: &checkout.config.adversarial_review,
            open_pull_request: &|branch| {
                let forge = build_forge_with_machine(&checkout.repo, &checkout.config, Some(&machine))?;
                let on_branch = forge.pull_request_for_branch(branch)?;
                Ok(on_branch.filter(|found| found.state == BranchPullRequestState::Open).map(|found| found.number))
            },
        })
    }
}

/// Reads the commit that the servitor of `assignment` puts to review from its worktree `checkout`.
fn committed_change(assignment: &Assignment, checkout: &IssueCheckout, issue: &IssueId) -> Result<CommittedChange> {
    let IssueCheckout { root, config, .. } = checkout;
    let branch = own_branch(checkout, issue)?;
    if LocalWorktreeManager.is_dirty(root)? {
        return Err(Error::Validation(
            "the worktree has uncommitted changes, and a review covers one commit. Commit them first".to_owned(),
        ));
    }
    let base = format!("origin/{}", config.default_branch);
    if !LocalWorktreeManager.has_commits_beyond(root, &base)? {
        return Err(Error::Validation(format!("`{branch}` has no commit of its own, so there is nothing to review")));
    }
    let author = AgentModel { harness: assignment.agent.harness.clone(), model: assignment.model.clone() };
    Ok(CommittedChange { branch, commit: commit_of(root, "HEAD")?, author })
}

/// Asks the daemon at `socket` what the reviews of the agent's change mean for a pull request in `repo`. `None` when no
/// daemon answers, or one from before the adversarial review does. Only the socket of a servitor has a desk, so no other agent has reviews.
///
/// # Errors
///
/// Returns [`Error::Config`] when the daemon gives no answer in time, and the daemon's own error when it fails.
pub(crate) fn ask_reviews_for_pull_request(socket: &Path, repo: &str) -> Result<Option<PullRequestReviews>> {
    call_if_live_within(socket, ANSWER_WITHIN, async |service: dc::divining_service::Client| {
        match reviews_for_pull_request(&service, repo).await {
            Err(err) if err.kind == capnp::ErrorKind::Unimplemented => Ok(None),
            answered => Ok(Some(answered?)),
        }
    })
    .map(Option::flatten)
}

async fn reviews_for_pull_request(
    service: &dc::divining_service::Client,
    repo: &str,
) -> capnp::Result<PullRequestReviews> {
    let Some(desk) = desk_of_servitor(service).await? else {
        return Ok(PullRequestReviews::Ended { section: None });
    };
    let mut call = desk.review_state_request();
    call.get().set_repo(repo);
    let answered = call.send().promise.await?;
    let answer = answered.get()?;
    let written = |text: String| (!text.is_empty()).then_some(text);
    let section = written(answer.get_section()?.to_string()?);
    Ok(match written(answer.get_missing()?.to_string()?) {
        Some(missing) => PullRequestReviews::Open { missing },
        None => PullRequestReviews::Ended { section },
    })
}
