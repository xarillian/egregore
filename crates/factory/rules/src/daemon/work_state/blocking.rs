//! Which requests to the operator the work of an issue waits on.

use std::collections::BTreeMap;

use super::{Condition, WorkState};
use crate::ports::{AnswerFrom, BlockingRequest, IssueId, RepoId};

/// Returns the requests to the operator that hold an issue in `states`. It reads what holds the work while the daemon
/// polls, so pausing the daemon changes none of them.
#[must_use]
pub fn blocking_requests(states: &BTreeMap<(RepoId, IssueId), WorkState>) -> Vec<BlockingRequest> {
    states
        .iter()
        .flat_map(|((repo, issue), state)| {
            state.conditions.iter().filter_map(move |condition| blocking_request(repo, issue, state, condition))
        })
        .collect()
}

/// Returns the request behind `condition`, or `None` when no board thread carries it.
fn blocking_request(
    repo: &RepoId,
    issue: &IssueId,
    state: &WorkState,
    condition: &Condition,
) -> Option<BlockingRequest> {
    if let Condition::Question { id, with: AnswerFrom::Operator } = condition {
        return Some(BlockingRequest::Question(id.clone()));
    }
    if let Condition::FileRequest { id, .. } = condition {
        return Some(BlockingRequest::FileRequest(id.clone()));
    }
    if matches!(condition, Condition::SpecWithOperator) {
        return Some(BlockingRequest::Spec { repo: repo.clone(), issue: issue.clone() });
    }
    let pull_request = state.pull_request.filter(|_| matches!(condition, Condition::HeldByLints { .. }))?;
    Some(BlockingRequest::LintHold { repo: repo.clone(), pull_request })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::super::Step;
    use super::*;

    #[test]
    fn only_a_question_a_file_a_spec_or_a_lint_hold_that_waits_on_the_operator_now_blocks_work() {
        // Setup
        let repo = RepoId::parse("acme/app").expect("repo");
        let issue = |number: u64| IssueId::GitHub(number);
        let state = |conditions: Vec<Condition>, standby_conditions: Vec<Condition>| WorkState {
            step: Step::PullRequest,
            conditions,
            standby_conditions,
            pull_request: Some(70),
        };
        let question = |id: &str, with| Condition::Question { id: id.to_owned(), with };
        let states = BTreeMap::from([
            (
                (repo.clone(), issue(1)),
                state(vec![question("q-1", AnswerFrom::Operator), question("q-2", AnswerFrom::Aeon)], Vec::new()),
            ),
            (
                (repo.clone(), issue(2)),
                state(
                    vec![Condition::FileRequest { id: "thr-2".to_owned(), title: "Bump ureq".to_owned() }],
                    Vec::new(),
                ),
            ),
            ((repo.clone(), issue(3)), state(vec![Condition::SpecWithOperator], Vec::new())),
            (
                (repo.clone(), issue(4)),
                state(vec![Condition::HeldByLints { reason: "comments".to_owned() }], Vec::new()),
            ),
            (
                (repo.clone(), issue(5)),
                state(vec![Condition::Ci], vec![Condition::SpecWithOperator, Condition::PollingPaused]),
            ),
        ]);

        // Execute
        let blocking = blocking_requests(&states);

        // Assert
        assert_eq!(
            blocking,
            [
                BlockingRequest::Question("q-1".to_owned()),
                BlockingRequest::FileRequest("thr-2".to_owned()),
                BlockingRequest::Spec { repo: repo.clone(), issue: issue(3) },
                BlockingRequest::LintHold { repo, pull_request: 70 },
            ]
        );
    }
}
