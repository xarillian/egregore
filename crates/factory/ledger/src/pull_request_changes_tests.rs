use std::collections::BTreeSet;

use egregore_factory_rules::ports::{
    IssueAction, IssueChoiceStore as _, IssueId, PullRequestAction, PullRequestChange, PullRequestChangeState,
    PullRequestChangeStore as _, RepoId, ShownPullRequest, UndoTime,
};

use crate::schema::init_schema;
use crate::{SqliteLedger, StateReader};

const NOW: UndoTime = UndoTime { from_ms: 1_000_000, length_ms: 10_000 };

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn issue() -> IssueId {
    IssueId::GitHub(7)
}

fn ledger() -> SqliteLedger {
    SqliteLedger::open_in_memory().expect("ledger")
}

fn shown(number: u64) -> ShownPullRequest {
    ShownPullRequest { repo: repo(), number, head_sha: format!("sha-{number}"), issue: Some(issue()) }
}

fn change(ledger: &SqliteLedger, number: u64, action: PullRequestAction) -> u64 {
    ledger.change_pull_request(&shown(number), action, NOW).expect("change").id
}

fn stored(ledger: &SqliteLedger, number: u64) -> Option<PullRequestChange> {
    ledger.pull_request_changes().expect("changes").remove(&(repo(), number))
}

fn state(ledger: &SqliteLedger, number: u64) -> Option<PullRequestChangeState> {
    stored(ledger, number).map(|change| change.state)
}

fn is_held(ledger: &SqliteLedger) -> bool {
    ledger.chosen_issues().expect("choices")[&(repo(), issue())].choice.held_at.is_some()
}

#[test]
fn a_change_is_stored_as_it_was_made_with_or_without_an_issue() {
    // Setup
    let ledger = ledger();
    let without_issue = ShownPullRequest { issue: None, ..shown(13) };

    // Execute
    let made = [shown(12), without_issue]
        .map(|shown| ledger.change_pull_request(&shown, PullRequestAction::SendBack, NOW).expect("change"));

    // Assert
    assert_eq!(made.clone().map(Some), [12, 13].map(|number| stored(&ledger, number)));
    assert_eq!(
        made.map(|change| (change.state, change.undo_until_ms)),
        [(PullRequestChangeState::Waiting, 1_010_000), (PullRequestChangeState::Waiting, 1_010_000)]
    );
}

#[test]
fn only_a_change_that_waits_or_was_refused_can_be_undone() {
    // Setup
    let ledger = ledger();
    let [waiting, applying, applied, refused] =
        [1, 2, 3, 4].map(|number| change(&ledger, number, PullRequestAction::Approve));
    for id in [applying, applied, refused] {
        ledger.take_up_pull_request_change(id).expect("take up").expect("a waiting change");
    }
    ledger.conclude_pull_request_change(applied, 1_010).expect("conclude");
    ledger.refuse_pull_request_change(refused, "HTTP 422").expect("refuse");

    // Execute
    let undone = [waiting, applying, applied, refused].map(|id| ledger.undo_pull_request_change(id).is_ok());

    // Assert
    assert_eq!(undone, [true, false, false, true]);
    let left = [1, 2, 3, 4].map(|number| state(&ledger, number));
    assert_eq!(left, [None, Some(PullRequestChangeState::Applying), Some(PullRequestChangeState::Applied), None]);
}

#[test]
fn a_second_action_replaces_one_that_waits_and_is_refused_while_the_first_is_applied() {
    // Setup
    let ledger = ledger();
    let approval = change(&ledger, 12, PullRequestAction::Approve);

    // Execute
    let send_back = change(&ledger, 12, PullRequestAction::SendBack);
    let replaced = ledger.take_up_pull_request_change(approval).expect("take up");
    ledger.take_up_pull_request_change(send_back).expect("take up").expect("a waiting change");
    let during = ledger.change_pull_request(&shown(12), PullRequestAction::Approve, NOW);

    // Assert
    assert_eq!(replaced, None);
    let refusal = during.expect_err("refused").to_string();
    assert!(refusal.contains("egregore is applying your last action on this pull request."), "{refusal}");
    assert_eq!(stored(&ledger, 12).map(|change| change.action), Some(PullRequestAction::SendBack));
}

#[test]
fn only_an_applied_approval_ends_the_operators_own_hold() {
    let cases = [(PullRequestAction::Approve, true), (PullRequestAction::SendBack, false)];
    for (action, releases) in cases {
        // Setup
        let ledger = ledger();
        ledger.change_issue(&repo(), &issue(), IssueAction::Hold, NOW).expect("hold");
        let id = change(&ledger, 12, action);
        ledger.take_up_pull_request_change(id).expect("take up").expect("a waiting change");
        ledger.refuse_pull_request_change(id, "HTTP 422").expect("refuse");
        let after_refusal = is_held(&ledger);

        // Execute
        ledger.send_pull_request_change_again(id, NOW).expect("send again");
        ledger.take_up_pull_request_change(id).expect("take up").expect("a waiting change");
        ledger.conclude_pull_request_change(id, 1_010).expect("conclude");

        // Assert
        assert!(after_refusal, "{action:?}");
        assert_eq!(is_held(&ledger), !releases, "{action:?}");
        assert_eq!(stored(&ledger, 12).and_then(|change| change.applied_at), Some(1_010), "{action:?}");
    }
}

#[test]
fn a_change_that_a_stopped_daemon_left_unfinished_is_not_applied_until_it_is_sent_again() {
    // Setup
    let ledger = ledger();
    let waiting = change(&ledger, 1, PullRequestAction::Approve);
    for number in [2, 3] {
        let id = change(&ledger, number, PullRequestAction::Approve);
        ledger.take_up_pull_request_change(id).expect("take up").expect("a waiting change");
        if number == 3 {
            ledger.conclude_pull_request_change(id, 1_010).expect("conclude");
        }
    }

    // Execute
    ledger.refuse_unfinished_pull_request_changes("The daemon stopped.").expect("refuse");
    let left = [1, 2, 3].map(|number| state(&ledger, number));
    let settled = ledger.take_up_pull_request_change(waiting).expect("take up");
    let again = ledger.send_pull_request_change_again(waiting, NOW).expect("send again");

    // Assert
    let refused = PullRequestChangeState::NotApplied { reason: "The daemon stopped.".to_owned() };
    assert_eq!(left, [Some(refused.clone()), Some(refused), Some(PullRequestChangeState::Applied)]);
    assert_eq!(settled, None);
    assert_eq!(Some(again), stored(&ledger, 1));
    assert_eq!(state(&ledger, 1), Some(PullRequestChangeState::Waiting));
}

#[test]
fn a_change_that_is_taken_up_or_sent_again_is_returned_with_its_new_state_and_undo_time() {
    // Setup
    let ledger = ledger();
    let id = change(&ledger, 12, PullRequestAction::Approve);

    // Execute
    let taken_up = ledger.take_up_pull_request_change(id).expect("take up").expect("a waiting change");
    let while_applying = stored(&ledger, 12);
    ledger.refuse_pull_request_change(id, "HTTP 422").expect("refuse");
    let later = UndoTime { from_ms: 5_000_000, length_ms: 8_000 };
    let again = ledger.send_pull_request_change_again(id, later).expect("send again");

    // Assert
    assert_eq!(taken_up.state, PullRequestChangeState::Applying);
    assert_eq!(Some(taken_up), while_applying);
    let waits = (PullRequestChangeState::Waiting, 5_008_000, 8_000);
    assert_eq!((again.state.clone(), again.undo_until_ms, again.undo_ms), waits);
    assert_eq!(Some(again), stored(&ledger, 12));
}

#[test]
fn only_the_changes_of_the_projects_closed_pull_requests_are_dropped() {
    // Setup
    let ledger = ledger();
    let other = RepoId::parse("acme/other").expect("repo");
    let elsewhere = ShownPullRequest { repo: other.clone(), ..shown(1) };
    ledger.change_pull_request(&elsewhere, PullRequestAction::Approve, NOW).expect("change");
    for number in [1, 2] {
        change(&ledger, number, PullRequestAction::Approve);
    }

    // Execute
    ledger.drop_changes_of_closed_pull_requests(&repo(), &BTreeSet::from([2])).expect("drop");

    // Assert
    let left: Vec<_> = ledger.pull_request_changes().expect("changes").into_keys().collect();
    assert_eq!(left, [(repo(), 2), (other, 1)]);
}

#[test]
fn a_version_11_ledger_gets_the_changes_of_pull_requests_and_a_reader_sees_them() {
    // Setup
    let folder = egregore_test_support::git::TempRepo::new("pull-request-changes").expect("folder");
    let path = folder.path.join("egregore.db");
    let ledger = SqliteLedger::open(&path).expect("ledger");
    ledger.conn.execute_batch("DROP TABLE pull_request_changes;").expect("version 11");

    // Execute
    init_schema(&ledger.conn).expect("migrate");
    change(&ledger, 12, PullRequestAction::Approve);

    // Assert
    let read = StateReader::open(&path).expect("reader").pull_request_changes().expect("changes");
    assert_eq!(read, ledger.pull_request_changes().expect("changes"));
    assert_eq!(read.len(), 1);
}
