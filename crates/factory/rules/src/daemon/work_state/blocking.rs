//! Which requests to the operator the work of an issue waits on.

use std::collections::BTreeMap;

use super::{Condition, WorkState, standing_spec};
use crate::daemon::reconciler::review_hold;
use crate::daemon::world::WorldView;
use crate::ports::{AnswerFrom, BlockingRequest, IssueId, OpenRequest, RepoId, RequestKind};

/// Returns the requests to the operator that hold an issue in `states`. It reads what holds the work while the daemon
/// polls, so pausing the daemon changes none of them.
///
/// A state names only the oldest open request of an agent, so this takes the others of that agent from the ledger. It
/// takes the specs from there too, because a state leaves out a spec with the operator while the spec's agent works.
#[must_use]
pub fn blocking_requests(
    world: &WorldView<'_>,
    states: &BTreeMap<(RepoId, IssueId), WorkState>,
) -> Vec<BlockingRequest> {
    let mut blocking = Vec::new();
    for ((repo, issue), state) in states {
        for condition in &state.conditions {
            if let Condition::Question { id, .. } | Condition::FileRequest { id, .. } = condition {
                blocking.extend(requests_beside(id, &world.ledger.open_requests));
            } else {
                blocking.extend(issue_request(repo, state, condition));
            }
        }
        blocking.extend(spec_with_operator(world, repo, issue));
    }
    blocking
}

fn spec_with_operator(world: &WorldView<'_>, repo: &RepoId, issue: &IssueId) -> Option<BlockingRequest> {
    let hold = review_hold(world, repo, standing_spec(world, repo, issue)?)?;
    (hold == Condition::SpecWithOperator).then(|| BlockingRequest::Spec { repo: repo.clone(), issue: issue.clone() })
}

/// Returns each request to the operator from the agent that asked for `id`, that one included.
fn requests_beside(id: &str, open_requests: &[OpenRequest]) -> Vec<BlockingRequest> {
    let Some(asked) = open_requests.iter().find(|request| request.id == id) else { return Vec::new() };
    open_requests.iter().filter(|request| request.agent == asked.agent).filter_map(request_to_operator).collect()
}

fn request_to_operator(request: &OpenRequest) -> Option<BlockingRequest> {
    match &request.kind {
        RequestKind::Approval { .. } => Some(BlockingRequest::Thread(request.id.clone())),
        RequestKind::Question(asked) => match asked.with {
            AnswerFrom::Operator => Some(BlockingRequest::Question(request.id.clone())),
            AnswerFrom::Aeon => None,
        },
    }
}

/// Returns the request behind `condition` when the issue itself waits on the operator: to start, or for its stalled
/// agent, the review of its change, or its lints.
fn issue_request(repo: &RepoId, state: &WorkState, condition: &Condition) -> Option<BlockingRequest> {
    if let Condition::StartWithOperator { thread }
    | Condition::StalledWithOperator { thread }
    | Condition::ReviewWithOperator { thread } = condition
    {
        return Some(BlockingRequest::Thread(thread.clone()));
    }
    let pull_request = state.pull_request.filter(|_| matches!(condition, Condition::HeldByLints { .. }))?;
    Some(BlockingRequest::LintHold { repo: repo.clone(), pull_request })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use egregore_contracts::SpecReview;

    use super::super::Step;
    use super::*;
    use crate::daemon::DaemonConfig;
    use crate::daemon::world::{LedgerSnapshot, PassOverlay, SubmittedSpec, WorldDiff, WorldSnapshot};
    use crate::ports::AskedQuestion;

    fn blocking(ledger: &LedgerSnapshot, states: &BTreeMap<(RepoId, IssueId), WorkState>) -> Vec<BlockingRequest> {
        let config = DaemonConfig::parse("[aeon]\n").expect("config");
        let snapshot =
            WorldSnapshot { projects: Vec::new(), terminals: Vec::new(), current_hour: 0, now_epoch_secs: 1 };
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        blocking_requests(
            &WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger, overlay: &overlay },
            states,
        )
    }

    fn submitted(review: SpecReview) -> SubmittedSpec {
        SubmittedSpec { episode: 0, revision: 1, review, delivered: BTreeSet::new() }
    }

    fn asked(id: &str, agent: &str, kind: RequestKind) -> OpenRequest {
        OpenRequest { id: id.to_owned(), agent: agent.to_owned(), asked_at: 1, kind }
    }

    fn question(with: AnswerFrom) -> RequestKind {
        RequestKind::Question(AskedQuestion {
            repo: "acme/app".to_owned(),
            issue: "#1".to_owned(),
            question: "Forks?".to_owned(),
            why: "Unsaid.".to_owned(),
            with,
        })
    }

    #[test]
    fn a_state_blocks_with_every_request_to_the_operator_of_its_agent_its_start_its_spec_and_its_lint_hold() {
        // Setup
        let repo = RepoId::parse("acme/app").expect("repo");
        let issue = |number: u64| IssueId::GitHub(number);
        let state = |conditions: Vec<Condition>, standby_conditions: Vec<Condition>| WorkState {
            step: Step::PullRequest,
            conditions,
            standby_conditions,
            pull_request: Some(70),
        };
        let approval = || RequestKind::Approval { title: "Bump ureq".to_owned() };
        let open_requests = vec![
            asked("q-1", "first", question(AnswerFrom::Aeon)),
            asked("q-2", "first", question(AnswerFrom::Operator)),
            asked("thr-3", "second", approval()),
            asked("thr-4", "second", approval()),
            asked("thr-5", "rested", approval()),
        ];
        let states = BTreeMap::from([
            (
                (repo.clone(), issue(1)),
                state(vec![Condition::Question { id: "q-1".to_owned(), with: AnswerFrom::Aeon }], Vec::new()),
            ),
            (
                (repo.clone(), issue(2)),
                state(
                    vec![Condition::FileRequest { id: "thr-3".to_owned(), title: "Bump ureq".to_owned() }],
                    Vec::new(),
                ),
            ),
            ((repo.clone(), issue(3)), state(vec![Condition::SpecWithOperator], Vec::new())),
            ((repo.clone(), issue(4)), state(vec![Condition::HeldByLints { reason: "names".to_owned() }], Vec::new())),
            (
                (repo.clone(), issue(5)),
                state(vec![Condition::Ci], vec![Condition::SpecWithOperator, Condition::PollingPaused]),
            ),
            (
                (repo.clone(), issue(6)),
                state(vec![Condition::StartWithOperator { thread: "thr-6".to_owned() }], Vec::new()),
            ),
        ]);

        let awaiting_handover = BTreeMap::from([((repo.clone(), issue(3)), submitted(SpecReview::WithOperator))]);
        let ledger = LedgerSnapshot { open_requests, awaiting_handover, ..LedgerSnapshot::default() };

        // Execute
        let blocking = blocking(&ledger, &states);

        // Assert
        assert_eq!(
            blocking,
            [
                BlockingRequest::Question("q-2".to_owned()),
                BlockingRequest::Thread("thr-3".to_owned()),
                BlockingRequest::Thread("thr-4".to_owned()),
                BlockingRequest::Spec { repo: repo.clone(), issue: issue(3) },
                BlockingRequest::LintHold { repo, pull_request: 70 },
                BlockingRequest::Thread("thr-6".to_owned()),
            ]
        );
    }

    #[test]
    fn a_spec_with_the_operator_blocks_while_its_agent_works_again_and_one_with_the_aeon_does_not() {
        // Setup
        let repo = RepoId::parse("acme/app").expect("repo");
        let [with_operator, with_aeon] = [1, 2].map(|number| (repo.clone(), IssueId::GitHub(number)));
        let writing = WorkState {
            step: Step::SpecReview,
            conditions: vec![Condition::WritingSpec],
            standby_conditions: vec![Condition::WritingSpec],
            pull_request: None,
        };
        let states = BTreeMap::from([(with_operator.clone(), writing.clone()), (with_aeon.clone(), writing)]);
        let awaiting_handover = BTreeMap::from([
            (with_operator, submitted(SpecReview::WithOperator)),
            (with_aeon, submitted(SpecReview::WithAeon)),
        ]);
        let ledger = LedgerSnapshot { awaiting_handover, ..LedgerSnapshot::default() };

        // Execute
        let blocking = blocking(&ledger, &states);

        // Assert
        assert_eq!(blocking, [BlockingRequest::Spec { repo, issue: IssueId::GitHub(1) }]);
    }
}
