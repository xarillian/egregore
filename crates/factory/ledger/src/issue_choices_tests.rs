use egregore_factory_rules::ports::{
    ClosedObservation, IssueAction, IssueChangeState, IssueChoice, IssueChoiceStore as _, IssueId, IssueState,
    IssueTriageGate, PullRequestEnding, PullRequestObservation, RepoId, SlotGate, StartChoice, StateStore as _,
    TrackedIssue, UndoTime,
};
use proptest::prelude::*;
use proptest::sample::select;

use crate::schema::init_schema;
use crate::{OpenIssue, SqliteLedger, StateReader};

const NOW: UndoTime = UndoTime { from_ms: 1_000_000, length_ms: 10_000 };
const SKIP_SLOTS: IssueAction =
    IssueAction::Start(StartChoice { triage: IssueTriageGate::Respected, slots: SlotGate::Skipped, at: 1_000 });

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn issue() -> IssueId {
    IssueId::GitHub(7)
}

fn ledger() -> SqliteLedger {
    SqliteLedger::open_in_memory().expect("ledger")
}

fn choice(ledger: &SqliteLedger, issue: &IssueId) -> IssueChoice {
    ledger.chosen_issues().expect("choices").remove(&(repo(), issue.clone())).unwrap_or_default().choice
}

fn change(ledger: &SqliteLedger, action: IssueAction) -> u64 {
    ledger.change_issue(&repo(), &issue(), action, NOW).expect("change").id
}

fn action() -> impl Strategy<Value = IssueAction> {
    select(vec![
        SKIP_SLOTS,
        IssueAction::Pause,
        IssueAction::Resume,
        IssueAction::Hold,
        IssueAction::Release,
        IssueAction::AddToQueue,
        IssueAction::RemoveFromQueue,
        IssueAction::BringBack,
    ])
}

#[test]
fn the_id_of_a_change_undoes_that_change_when_other_issues_have_choices() {
    // Setup
    let ledger = ledger();
    ledger.change_issue(&repo(), &IssueId::GitHub(8), SKIP_SLOTS, NOW).expect("start another issue");
    ledger.change_issue(&repo(), &IssueId::GitHub(9), IssueAction::Hold, NOW).expect("hold another issue");

    // Execute
    let id = change(&ledger, IssueAction::Hold);
    let undone = ledger.undo_issue_change(id, NOW.from_ms).expect("undo");

    // Assert
    assert_eq!((undone.issue, undone.action), (issue(), IssueAction::Hold));
    assert_eq!(choice(&ledger, &issue()), IssueChoice::default());
}

proptest! {
    #[test]
    fn undoing_a_change_restores_the_choice_that_the_earlier_changes_left(
        earlier in proptest::collection::vec(action(), 0..4),
        last in action(),
    ) {
        // Setup
        let ledger = ledger();
        for action in earlier {
            let id = change(&ledger, action);
            ledger.settle_issue_change(id).expect("settle");
        }
        let before = choice(&ledger, &issue());

        // Execute
        let id = change(&ledger, last);
        let while_open = choice(&ledger, &issue());
        ledger.undo_issue_change(id, NOW.from_ms).expect("undo");

        // Assert
        prop_assert_eq!(choice(&ledger, &issue()), before);
        prop_assert_eq!(while_open, if last.waits() { before } else { before.after(last, NOW.from_secs()) });
    }
}

#[test]
fn a_start_changes_the_choice_only_when_it_is_settled() {
    // Setup
    let ledger = ledger();
    let id = change(&ledger, SKIP_SLOTS);
    let waiting = choice(&ledger, &issue());

    // Execute
    let settled = ledger.settle_issue_change(id).expect("settle").expect("a waiting change");
    let again = ledger.settle_issue_change(id).expect("settle");

    // Assert
    assert_eq!(waiting, IssueChoice::default());
    assert_eq!(settled.state, IssueChangeState::Applied);
    assert_eq!(again, None);
    assert_eq!(choice(&ledger, &issue()).start.map(|start| start.slots), Some(SlotGate::Skipped));
    ledger.undo_issue_change(id, NOW.from_ms).expect_err("a settled start cannot be undone");
}

#[test]
fn a_new_change_applies_the_one_that_waits_and_the_old_id_undoes_nothing() {
    // Setup
    let ledger = ledger();
    let start = change(&ledger, SKIP_SLOTS);

    // Execute
    change(&ledger, IssueAction::Hold);
    let undo = ledger.undo_issue_change(start, NOW.from_ms).expect_err("replaced");

    // Assert
    assert!(undo.to_string().contains("This can no longer be undone."), "{undo}");
    let choice = choice(&ledger, &issue());
    assert!(choice.start.is_some() && choice.held_at.is_some(), "{choice:?}");
}

#[test]
fn a_repeated_start_or_resume_takes_the_place_of_the_one_that_waits_so_an_undo_takes_back_both() {
    for action in [SKIP_SLOTS, IssueAction::Resume] {
        // Setup
        let ledger = ledger();
        change(&ledger, IssueAction::Pause);
        let before = choice(&ledger, &issue());
        change(&ledger, action);

        // Execute
        let again = change(&ledger, action);
        ledger.undo_issue_change(again, NOW.from_ms).expect("undo");

        // Assert
        assert_eq!(choice(&ledger, &issue()), before, "{action:?}");
    }
}

#[test]
fn bringing_back_removed_issues_leaves_one_that_the_operator_started_since() {
    // Setup
    let ledger = ledger();
    change(&ledger, IssueAction::RemoveFromQueue);
    let start = change(&ledger, SKIP_SLOTS);

    // Execute
    let changes = ledger.bring_back_removed(&repo(), NOW).expect("bring back");
    ledger.undo_issue_change(start, NOW.from_ms).expect("the start can still be undone");

    // Assert
    assert_eq!(changes, []);
    assert_eq!(choice(&ledger, &issue()).start, None);
}

#[test]
fn a_change_cannot_be_undone_once_its_undo_time_ends() {
    // Setup
    let ledger = ledger();
    let id = change(&ledger, IssueAction::Hold);

    // Execute
    let late = ledger.undo_issue_change(id, NOW.until_ms());

    // Assert
    late.expect_err("too late");
    assert!(choice(&ledger, &issue()).held_at.is_some());
}

#[test]
fn a_claim_takes_the_start_for_good_and_leaves_its_slot_gate_for_the_hand_over() {
    // Setup
    let ledger = ledger();
    let start = change(&ledger, SKIP_SLOTS);
    ledger.settle_issue_change(start).expect("settle");
    let hold = change(&ledger, IssueAction::Hold);

    // Execute
    ledger.take_start(&repo(), &issue()).expect("claim");
    let claimed = choice(&ledger, &issue());
    ledger.undo_issue_change(hold, NOW.from_ms).expect("undo");

    // Assert
    assert_eq!((claimed.start, claimed.handover_slots), (None, SlotGate::Skipped));
    let undone = choice(&ledger, &issue());
    assert_eq!((undone.start, undone.held_at, undone.handover_slots), (None, None, SlotGate::Skipped));
}

#[test]
fn a_claim_takes_a_start_whose_undo_time_still_runs_so_it_starts_nothing_later() {
    // Setup
    let ledger = ledger();
    let start = change(&ledger, SKIP_SLOTS);

    // Execute
    ledger.take_start(&repo(), &issue()).expect("claim");
    let settled = ledger.settle_issue_change(start).expect("settle");

    // Assert
    let claimed = choice(&ledger, &issue());
    assert_eq!((settled, claimed.start, claimed.handover_slots), (None, None, SlotGate::Skipped));
    assert!(ledger.undo_issue_change(start, NOW.from_ms).is_err());
}

#[test]
fn what_an_earlier_daemon_left_waiting_is_not_applied_until_it_is_sent_again() {
    // Setup
    let ledger = ledger();
    let id = change(&ledger, SKIP_SLOTS);
    ledger.mark_issue_changes_not_applied().expect("mark");
    let settled = ledger.settle_issue_change(id).expect("settle");

    // Execute
    let again = ledger.send_issue_change_again(id, NOW).expect("send again");
    ledger.settle_issue_change(id).expect("settle");

    // Assert
    assert_eq!(settled, None);
    assert_eq!(again.state, IssueChangeState::Waiting);
    assert!(choice(&ledger, &issue()).start.is_some());
}

#[test]
fn bringing_back_removed_issues_leaves_other_projects_and_each_undo_the_other_issues() {
    // Setup
    let ledger = ledger();
    let other = RepoId::parse("acme/other").expect("repo");
    for (repo, issue) in [(repo(), 7), (repo(), 8), (other.clone(), 7)] {
        ledger.change_issue(&repo, &IssueId::GitHub(issue), IssueAction::RemoveFromQueue, NOW).expect("remove");
    }

    // Execute
    let changes = ledger.bring_back_removed(&repo(), NOW).expect("bring back");
    ledger.undo_issue_change(changes[0].id, NOW.from_ms).expect("undo");

    // Assert
    let chosen = ledger.chosen_issues().expect("choices");
    let removed: Vec<_> = chosen.iter().filter(|(_, chosen)| chosen.choice.is_removed()).map(|(key, _)| key).collect();
    assert_eq!(removed, [&(repo(), IssueId::GitHub(7)), &(other, IssueId::GitHub(7))]);
}

#[test]
fn choices_survive_a_restart_until_the_issue_closes() {
    // Setup
    let folder = egregore_test_support::git::TempRepo::new("issue-choices").expect("folder");
    let path = folder.path.join("egregore.db");
    {
        let ledger = SqliteLedger::open(&path).expect("ledger");
        change(&ledger, IssueAction::AddToQueue);
    }
    let ledger = SqliteLedger::open(&path).expect("ledger");
    let after_restart = StateReader::open(&path).expect("reader").chosen_issues().expect("choices");
    let tracked = |state| TrackedIssue {
        id: issue(),
        title: "Fix it".to_owned(),
        state,
        opened_at: 100,
        closed_at: None,
        updated_at: 200,
    };
    ledger.observe_issues(&repo(), "github", &[tracked(IssueState::Open)]).expect("issues");
    ledger.drop_choices_of_closed_issues(&repo()).expect("drop");
    let while_open = choice(&ledger, &issue());
    let open = StateReader::open(&path).expect("reader").open_issues().expect("open issues");

    // Execute
    ledger.observe_issues(&repo(), "github", &[tracked(IssueState::Closed)]).expect("issues");
    ledger.drop_choices_of_closed_issues(&repo()).expect("drop");

    // Assert
    assert!(after_restart[&(repo(), issue())].choice.added_at().is_some());
    assert!(while_open.added_at().is_some());
    assert_eq!(open, [OpenIssue { repo: repo(), issue: "#7".to_owned(), title: "Fix it".to_owned() }]);
    assert!(ledger.chosen_issues().expect("choices").is_empty());
}

#[test]
fn a_hold_on_a_closed_issue_stays_until_its_pull_request_closes_too() {
    for issue in [IssueId::GitHub(7), IssueId::Linear("OPS-7".to_owned())] {
        // Setup
        let ledger = ledger();
        ledger.change_issue(&repo(), &issue, IssueAction::Hold, NOW).expect("hold");
        let closed = TrackedIssue {
            id: issue.clone(),
            title: "Fix it".to_owned(),
            state: IssueState::Closed,
            opened_at: 100,
            closed_at: Some(200),
            updated_at: 200,
        };
        ledger.observe_issues(&repo(), "tracker", &[closed]).expect("issues");
        let open = PullRequestObservation {
            number: 51,
            issue: Some(issue.clone()),
            title: "Fix it".to_owned(),
            opened_at: None,
            head_sha: "abc1234".to_owned(),
            ci: "passed".to_owned(),
            ci_run: None,
            review: None,
        };
        ledger.observe_pull_requests(&repo(), &[open], &[], 300).expect("open pull request");

        // Execute
        ledger.drop_choices_of_closed_issues(&repo()).expect("drop");
        let while_open = choice(&ledger, &issue);
        let merged = ClosedObservation {
            number: 51,
            ending: PullRequestEnding::Merged,
            title: "Fix it".to_owned(),
            url: "https://github.com/acme/app/pull/51".to_owned(),
            ended_at: 400,
        };
        ledger.observe_pull_requests(&repo(), &[], &[merged], 400).expect("merged pull request");
        ledger.drop_choices_of_closed_issues(&repo()).expect("drop");

        // Assert
        assert!(while_open.held_at.is_some(), "{issue}");
        assert!(ledger.chosen_issues().expect("choices").is_empty(), "{issue}");
    }
}

#[test]
fn upgrading_a_version_10_ledger_adds_the_issue_choices() {
    // Setup
    let ledger = ledger();
    ledger.conn.execute_batch("DROP TABLE issue_choices; DROP TABLE issue_changes;").expect("version 10");

    // Execute
    init_schema(&ledger.conn).expect("migrate");

    // Assert
    change(&ledger, IssueAction::Hold);
    assert!(choice(&ledger, &issue()).held_at.is_some());
}
