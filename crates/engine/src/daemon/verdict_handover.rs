//! Tells the implementing agent when review triage changes its verdict on the agent's pull request, so an agent
//! waiting on a hold learns of a bypass without the maintainer relaying it.

use egregore_domain::daemon::implementing_agent::{ImplementingAgent, find_implementing_agent};
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{Checkout, CommitStatus, OpenPullRequest, RepoId, TerminalInfo};

use super::{DaemonDeps, ProjectHandle, ReadPolicy};
use crate::merge_rule::REVIEW_TRIAGE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HandoverStatus {
    Done,
    Skipped,
}

struct Failure {
    call: &'static str,
    error: Error,
}

type Outcome<T> = std::result::Result<T, Failure>;

fn attempt<T>(call: &'static str, result: Result<T>) -> Outcome<T> {
    result.map_err(|error| Failure { call, error })
}

/// Hands each changed `Review triage` verdict on an open pull request of `project` to its implementing agent.
pub(super) fn hand_over_review_verdicts(
    deps: &DaemonDeps<'_>,
    project: &ProjectHandle<'_>,
    open_prs: &[OpenPullRequest],
    terminals: &[TerminalInfo],
    policy: ReadPolicy,
) -> Result<HandoverStatus> {
    if open_prs.is_empty() {
        return Ok(HandoverStatus::Done);
    }
    match hand_over_project_verdicts(deps, project, open_prs, terminals) {
        Ok(()) => Ok(HandoverStatus::Done),
        Err(Failure { call, error }) => match policy {
            ReadPolicy::Strict => deps.check(Some(&project.repo), call, Err(error)),
            ReadPolicy::BestEffort => {
                deps.log.record(&DaemonEvent::ReconcilerSkipped {
                    reconciler: "verdict handover",
                    repo: Some(&project.repo),
                    call,
                    error: &error,
                })?;
                Ok(HandoverStatus::Skipped)
            }
        },
    }
}

fn hand_over_project_verdicts(
    deps: &DaemonDeps<'_>,
    project: &ProjectHandle<'_>,
    open_prs: &[OpenPullRequest],
    terminals: &[TerminalInfo],
) -> Outcome<()> {
    let checkouts = attempt("list checkouts", deps.worktrees.list_checkouts(&project.path))?;
    for pr in open_prs {
        hand_over_review_verdict(deps, project, pr, &checkouts, terminals)?;
    }
    Ok(())
}

fn hand_over_review_verdict(
    deps: &DaemonDeps<'_>,
    project: &ProjectHandle<'_>,
    pr: &OpenPullRequest,
    checkouts: &[Checkout],
    terminals: &[TerminalInfo],
) -> Outcome<()> {
    let ImplementingAgent::Ready(agent) = find_implementing_agent(&pr.head_ref, checkouts, terminals) else {
        return Ok(());
    };
    let ledger_repo = project.repo.to_string();
    let last =
        attempt("read handed-over verdict", deps.ledger.handed_over_verdict(&ledger_repo, pr.number, &pr.head_sha))?;
    if pr.review_triage.is_some() && last.as_ref() == pr.review_triage.as_ref() {
        return Ok(());
    }
    let Some(status) = attempt("read review triage status", project.forge.commit_status(&pr.head_sha, REVIEW_TRIAGE))?
    else {
        return Ok(());
    };
    if last.as_ref() == Some(&status.verdict) {
        return Ok(());
    }

    let message = verdict_message(&project.repo, pr, &status);
    attempt("send verdict to agent", deps.launcher.send(&agent.address, &message))?;
    attempt(
        "record handed-over verdict",
        deps.ledger.record_handed_over_verdict(&ledger_repo, pr.number, &pr.head_sha, &status.verdict),
    )?;
    attempt(
        "write daemon log",
        deps.log.record(&DaemonEvent::VerdictHandedOver {
            repo: &project.repo,
            pr_number: pr.number,
            terminal: &agent.address,
            verdict: &status.verdict,
        }),
    )
}

fn verdict_message(repo: &RepoId, pr: &OpenPullRequest, status: &CommitStatus) -> String {
    let CommitStatus { verdict, target_url } = status;
    let run = if target_url.is_empty() { String::new() } else { format!(" Triage run: {target_url}") };
    format!(
        "Review triage on {repo} pull request #{} at {} is now {}: {}.{run} Act on this verdict as your instructions \
         say.",
        pr.number, pr.head_sha, verdict.state, verdict.description
    )
}

#[cfg(test)]
mod tests {
    use egregore_domain::ports::{CommitStatus, HeadCi, OpenPullRequest, RepoId, StatusVerdict};

    use super::verdict_message;

    fn bypassed(target_url: &str) -> CommitStatus {
        CommitStatus {
            verdict: StatusVerdict {
                state: "success".to_owned(),
                description: "Bypassed by the maintainer".to_owned(),
            },
            target_url: target_url.to_owned(),
        }
    }

    #[test]
    fn the_message_names_the_pull_request_its_head_the_verdict_and_the_triage_run() {
        let repo = RepoId::parse("acme/app").expect("slug");
        let pr = OpenPullRequest {
            number: 106,
            title: "Fix 106".to_owned(),
            head_sha: "abc123".to_owned(),
            head_ref: "egregore/106".to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Passed,
            review_triage: None,
            new_comments: Vec::new(),
        };

        let linked = verdict_message(&repo, &pr, &bypassed("https://ci.example/runs/9"));
        let unlinked = verdict_message(&repo, &pr, &bypassed(""));

        assert_eq!(
            linked,
            "Review triage on acme/app pull request #106 at abc123 is now success: Bypassed by the maintainer. Triage \
             run: https://ci.example/runs/9 Act on this verdict as your instructions say."
        );
        assert!(!unlinked.contains("Triage run"), "{unlinked}");
    }
}
