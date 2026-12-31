use super::*;
use egregore_contracts::issue_control::{IssueActionKind, IssueTriageGate, SlotGate};

const NOW_MS: u64 = 1_000_000;

fn change(undo_until_ms: u64, state: IssueChangeState) -> RecentIssueChange {
    RecentIssueChange {
        id: 1,
        work: "acme/app#7".into(),
        project: "acme/app".into(),
        issue: "#7".into(),
        action: IssueActionKind::Hold,
        undo_until_ms,
        undo_ms: 10_000,
        state,
    }
}

#[test]
fn the_next_round_comes_once_the_undo_time_of_a_change_that_has_one_ends() {
    // Setup
    let not_applied = change(NOW_MS + 100, IssueChangeState::NotApplied);
    let applied = change(NOW_MS + 500, IssueChangeState::Applied);

    // Execute
    let waits = [vec![not_applied.clone()], vec![not_applied, applied]]
        .map(|changes| until_next_round(change_ends(&changes), NOW_MS));

    // Assert
    assert_eq!(waits, [READ_EVERY, Duration::from_millis(500) + APPLIED_WITHIN]);
}

#[test]
fn only_what_may_ask_the_tracker_or_the_forge_waits_for_it_and_only_a_search_changes_no_work() {
    // Setup
    let work = || "acme/app#7".to_owned();
    let requests = [
        WorkRequest::Start(work(), IssueTriageGate::Respected, SlotGate::Respected),
        WorkRequest::Change(work(), IssueActionKind::AddToQueue),
        WorkRequest::Change(work(), IssueActionKind::Hold),
        WorkRequest::FindOutsideQueue("tags".into()),
        WorkRequest::SendPullRequestAgain(1),
        WorkRequest::UndoPullRequest(1),
    ];

    // Execute
    let answers = requests.map(|request| (request.may_ask_tracker(), request.changes_work()));

    // Assert
    assert_eq!(answers, [(true, true), (true, true), (false, true), (false, false), (true, true), (false, true)]);
}
