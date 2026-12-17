//! Tells the implementing agent when review triage changes its verdict on the agent's pull request, so an agent
//! waiting on a hold learns of a maintainer approval without the maintainer relaying it.

use egregore_domain::daemon::effect::pr_subject;
use egregore_domain::daemon::implementing_agent::ImplementingAgent;
use egregore_domain::daemon::slots::Slots;
use egregore_domain::daemon::world::WorldView;
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{CommitStatus, HeldMessage, OpenPullRequest, RepoId};

use super::{DaemonDeps, ProjectHandle, ReadPolicy};
use crate::demiurge::DEMIURGE_REPORT_INSTRUCTION;
use crate::merge_rule::REVIEW_TRIAGE;

/// Whether a project's verdict handover ran or was skipped after a best-effort read failure.
pub(super) enum Handover {
    /// Carries the terminal addresses that received a message and the messages held for want of a slot.
    Done {
        messaged: Vec<String>,
        held: Vec<HeldMessage>,
    },
    Skipped,
}

/// What became of one verdict message.
enum Delivery {
    Sent(String),
    Held(HeldMessage),
}

struct Failure {
    call: &'static str,
    error: Error,
}

type Outcome<T> = std::result::Result<T, Failure>;

fn attempt<T>(call: &'static str, result: Result<T>) -> Outcome<T> {
    result.map_err(|error| Failure { call, error })
}

/// Hands each changed `Review triage` verdict on an open pull request of `project` to its implementing agent once
/// the agent has a slot in `slots`, and returns the terminal addresses that received a message and the messages held.
pub(super) fn hand_over_review_verdicts(
    deps: &DaemonDeps<'_>,
    project: &ProjectHandle<'_>,
    open_prs: &[OpenPullRequest],
    view: &WorldView<'_>,
    slots: &mut Slots,
    policy: ReadPolicy,
) -> Result<Handover> {
    match hand_over_project_verdicts(deps, project, open_prs, view, slots) {
        Ok(deliveries) => {
            let (mut messaged, mut held) = (Vec::new(), Vec::new());
            for delivery in deliveries {
                match delivery {
                    Delivery::Sent(address) => messaged.push(address),
                    Delivery::Held(message) => held.push(message),
                }
            }
            Ok(Handover::Done { messaged, held })
        }
        Err(Failure { call, error }) => match policy {
            ReadPolicy::Strict => deps.check(Some(&project.repo), call, Err(error)),
            ReadPolicy::BestEffort => {
                deps.log.record(&DaemonEvent::ReconcilerSkipped {
                    reconciler: "verdict handover",
                    repo: Some(&project.repo),
                    call,
                    error: &error,
                })?;
                Ok(Handover::Skipped)
            }
        },
    }
}

fn hand_over_project_verdicts(
    deps: &DaemonDeps<'_>,
    project: &ProjectHandle<'_>,
    open_prs: &[OpenPullRequest],
    view: &WorldView<'_>,
    slots: &mut Slots,
) -> Outcome<Vec<Delivery>> {
    let mut deliveries = Vec::new();
    for pr in open_prs {
        if let Some(delivery) = hand_over_review_verdict(deps, project, pr, view, slots)? {
            deliveries.push(delivery);
        }
    }
    Ok(deliveries)
}

fn hand_over_review_verdict(
    deps: &DaemonDeps<'_>,
    project: &ProjectHandle<'_>,
    pr: &OpenPullRequest,
    view: &WorldView<'_>,
    slots: &mut Slots,
) -> Outcome<Option<Delivery>> {
    let ImplementingAgent::Ready(agent) = view.pr_agent(&project.repo, pr) else {
        return Ok(None);
    };
    let ledger_repo = project.repo.to_string();
    let last =
        attempt("read handed-over verdict", deps.ledger.handed_over_verdict(&ledger_repo, pr.number, &pr.head_sha))?;
    if pr.review_triage.is_some() && last.as_ref() == pr.review_triage.as_ref() {
        return Ok(None);
    }
    let Some(status) = attempt("read review triage status", project.forge.commit_status(&pr.head_sha, REVIEW_TRIAGE))?
    else {
        return Ok(None);
    };
    if !status
        .verdict
        .is_trusted_review_triage(project.config.forge.kind, project.config.tracker.effective_maintainer(&project.repo))
    {
        return Ok(None);
    }
    if last.as_ref() == Some(&status.verdict) {
        return Ok(None);
    }
    if !status.verdict.passed() && awaits_maintainer_reapproval(deps, project, pr, view)? {
        return Ok(None);
    }

    if let Err(reason) = slots.grant(view, agent) {
        let held = HeldMessage {
            terminal: agent.address.clone(),
            about: format!("review triage verdict {} on pull request #{}", status.verdict.state, pr.number),
            reason: reason.to_string(),
        };
        attempt("write daemon log", deps.log.record(&DaemonEvent::MessageHeld { repo: &project.repo, held: &held }))?;
        return Ok(Some(Delivery::Held(held)));
    }
    let demiurge = if view.is_demiurge_live() { DemiurgePresence::Live } else { DemiurgePresence::Absent };
    let message = verdict_message(&project.repo, pr, &status, demiurge);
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
    )?;
    Ok(Some(Delivery::Sent(agent.address.clone())))
}

/// Returns whether `pr.head_sha` was created by updating an already-approved branch, so a hold on this head waits for
/// fresh maintainer approval rather than agent work.
fn awaits_maintainer_reapproval(
    deps: &DaemonDeps<'_>,
    project: &ProjectHandle<'_>,
    pr: &OpenPullRequest,
    view: &WorldView<'_>,
) -> Outcome<bool> {
    if view
        .pending_branch_updates(&project.repo)
        .iter()
        .any(|update| update.pr_number == pr.number && update.was_approved && update.old_head_sha != pr.head_sha)
    {
        return Ok(true);
    }
    let suffix = format!("->{}", pr.head_sha);
    let notices = attempt(
        "read reapproval notices",
        deps.ledger.applied_effects("reapproval-notice", &pr_subject(&project.repo, pr.number)),
    )?;
    Ok(notices.iter().any(|effect| effect.event.ends_with(&suffix)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DemiurgePresence {
    Live,
    Absent,
}

const VERDICT_MESSAGE: &str = include_str!("prompts/verdict_message.md").trim_ascii_end();
const VERDICT_TRIAGE_RUN: &str = include_str!("prompts/verdict_triage_run.md").trim_ascii_end();

fn verdict_message(repo: &RepoId, pr: &OpenPullRequest, status: &CommitStatus, demiurge: DemiurgePresence) -> String {
    let CommitStatus { verdict, target_url, .. } = status;
    let triage_run = if target_url.is_empty() {
        String::new()
    } else {
        format!(" {}", VERDICT_TRIAGE_RUN.replace("{{target_url}}", target_url))
    };
    let base = VERDICT_MESSAGE
        .replace("{{repo}}", &repo.to_string())
        .replace("{{pr_number}}", &pr.number.to_string())
        .replace("{{head_sha}}", &pr.head_sha)
        .replace("{{state}}", &verdict.state)
        .replace("{{triage_run}}", &triage_run)
        .replace("{{description}}", &verdict.description);
    if demiurge == DemiurgePresence::Live { format!("{base} {DEMIURGE_REPORT_INSTRUCTION}") } else { base }
}

#[cfg(test)]
mod tests {
    use egregore_domain::ports::{CommitStatus, HeadCi, Mergeability, OpenPullRequest, RepoId, StatusVerdict};

    use super::{DemiurgePresence, verdict_message};

    fn succeeded(description: &str, target_url: &str) -> CommitStatus {
        CommitStatus {
            verdict: StatusVerdict {
                state: "success".to_owned(),
                description: description.to_owned(),
                creator: Some("github-actions[bot]".to_owned()),
            },
            target_url: target_url.to_owned(),
            created_at_epoch_secs: 0,
        }
    }

    fn approved(target_url: &str) -> CommitStatus {
        succeeded("Approved by the maintainer", target_url)
    }

    fn pull_request() -> OpenPullRequest {
        OpenPullRequest {
            mergeable: Mergeability::Unknown,
            unresolved_threads: false,
            number: 106,
            approval: egregore_domain::ports::Approval::None,
            title: "Fix 106".to_owned(),
            head_sha: "abc123".to_owned(),
            head_ref: "egregore/106".to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Passed,
            review_triage: None,
            body: String::new(),
            label_actors: Vec::new(),
        }
    }

    #[test]
    fn the_message_names_the_pull_request_its_head_the_verdict_and_the_triage_run() {
        let repo = RepoId::parse("acme/app").expect("slug");
        let pr = pull_request();

        let linked = verdict_message(&repo, &pr, &approved("https://ci.example/runs/9"), DemiurgePresence::Absent);
        let unlinked = verdict_message(&repo, &pr, &approved(""), DemiurgePresence::Absent);
        let with_demiurge = verdict_message(&repo, &pr, &approved(""), DemiurgePresence::Live);

        assert_eq!(
            linked,
            "Review triage on acme/app pull request #106 at abc123 is now success: Approved by the maintainer. Triage \
             run: https://ci.example/runs/9 If the verdict is a classifier hold (such as `Requires maintainer review: \
             Classifier held diff`) or a size hold, wait on maintainer review and make no code changes unless it names \
             a failing lint or fixed-rule failure."
        );
        assert!(!unlinked.contains("Triage run"), "{unlinked}");
        assert!(!unlinked.contains("hc send egregore-demiurge"), "{unlinked}");
        assert!(with_demiurge.contains("hc send egregore-demiurge"), "{with_demiurge}");
    }

    #[test]
    fn a_classifier_hold_tells_the_agent_to_wait_without_editing_code() {
        let repo = RepoId::parse("acme/app").expect("slug");
        let status = CommitStatus {
            verdict: StatusVerdict {
                state: "action_required".to_owned(),
                description: "Requires maintainer review: Classifier held diff".to_owned(),
                creator: Some("github-actions[bot]".to_owned()),
            },
            target_url: String::new(),
            created_at_epoch_secs: 0,
        };

        let message = verdict_message(&repo, &pull_request(), &status, DemiurgePresence::Absent);

        assert!(message.contains("Requires maintainer review: Classifier held diff"), "{message}");
        assert!(message.contains("wait on maintainer review and make no code changes"), "{message}");
    }

    #[test]
    fn a_passing_verdict_hands_the_agent_each_failing_lint_with_its_score_and_floor() {
        let repo = RepoId::parse("acme/app").expect("slug");
        let status =
            succeeded("May merge on its own; lint:comments failed (restates; passing choices 0.57, needs 0.60)", "");

        let message = verdict_message(&repo, &pull_request(), &status, DemiurgePresence::Absent);

        assert!(
            message.contains(
                "is now success: May merge on its own; lint:comments failed (restates; passing choices 0.57, needs 0.60)."
            ),
            "{message}"
        );
    }
}
