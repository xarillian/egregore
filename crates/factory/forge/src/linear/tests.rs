use egregore_factory_rules::config::LinearStates;
use egregore_factory_rules::error::Result;

use super::types::{Nodes, RawTeam, RawWorkflowState};
use super::{LinearAdapter, LinearAuth};

/// Builds the team `OPS` from `(id, name, type)` states.
fn team(states: &[(&str, &str, &str)]) -> RawTeam {
    let nodes = states
        .iter()
        .map(|(id, name, kind)| RawWorkflowState {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            kind: (*kind).to_owned(),
        })
        .collect();
    RawTeam { id: "team-ops".to_owned(), key: "OPS".to_owned(), states: Nodes { nodes } }
}

/// Picks the unqueued state of `team` for a project that triages from `Inbox` and holds unready issues in `Todo`.
fn unqueued_state(team: &RawTeam) -> Result<String> {
    let states = LinearStates { triage: "Inbox".to_owned(), not_ready: "Todo".to_owned(), ..LinearStates::default() };
    LinearAdapter::new(LinearAuth::ApiKey("lin_key".to_owned()), states).unqueued_state_id(team).map(str::to_owned)
}

#[test]
fn a_new_issue_waits_in_the_not_ready_state_before_any_backlog_state() {
    // Setup
    let team = team(&[("st-icebox", "Icebox", "backlog"), ("st-todo", "Todo", "unstarted")]);

    // Execute
    let state = unqueued_state(&team).expect("state");

    // Assert
    assert_eq!(state, "st-todo");
}

#[test]
fn without_a_not_ready_state_a_new_issue_waits_in_a_backlog_state_no_stage_uses() {
    // Setup
    let team =
        team(&[("st-doing", "Doing", "started"), ("st-inbox", "Inbox", "backlog"), ("st-icebox", "Icebox", "backlog")]);

    // Execute
    let state = unqueued_state(&team).expect("state");

    // Assert
    assert_eq!(state, "st-icebox");
}

#[test]
fn a_team_with_no_unqueued_state_is_an_error_naming_the_setting() {
    // Setup
    let team = team(&[("st-doing", "Doing", "started"), ("st-inbox", "Inbox", "backlog")]);

    // Execute
    let err = unqueued_state(&team).expect_err("no state");

    // Assert
    assert!(err.to_string().contains("Linear team `OPS` has no `Todo` state"), "{err}");
    assert!(err.to_string().contains("tracker.not_ready_state"), "{err}");
}
