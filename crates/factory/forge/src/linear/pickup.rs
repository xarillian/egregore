//! Builds the Linear `IssueFilter` that lists a team under a `[pickup]` filter.

use serde_json::{Value, json};

use egregore_factory_rules::error::Result;
use egregore_factory_rules::labels::Priority;
use egregore_factory_rules::pickup::{AssigneeTerm, PickupFilter, linear_raw_filter};

use super::relations::{CLOSED_TYPES, FINISHED_TYPES};

/// Workflow state names the listing reads: the unclaimed states the pickup filter narrows, and the claimed state it
/// leaves alone.
pub(super) struct ListedStates<'a> {
    pub(super) unclaimed: [&'a str; 3],
    pub(super) claimed: &'a str,
}

/// Returns the filter for `team_key`'s staged issues: every claimed issue, and each unclaimed one that passes
/// `filter`. `project_id` is the ID of the filter's project, which Linear matches by ID.
pub(super) fn open_issues_filter(
    filter: &PickupFilter,
    team_key: &str,
    states: &ListedStates<'_>,
    maintainer: Option<&str>,
    project_id: Option<&str>,
) -> Result<Value> {
    let claimed = json!({ "state": { "name": { "in": [states.claimed] } } });
    let team = json!({ "key": { "eq": team_key } });
    let Some(passing) = passing_parts(filter, maintainer, project_id)? else {
        return Ok(json!({ "team": team, "or": [claimed] }));
    };
    let mut parts = vec![json!({ "state": { "name": { "in": states.unclaimed } } })];
    parts.extend(status_part(filter));
    parts.extend(passing);
    Ok(json!({ "team": team, "or": [claimed, { "and": parts }] }))
}

/// Returns the filter for the issues of `team_key` with one of `numbers` that are open and pass `filter`, at any stage.
/// `None` when the filter names no assignee, so that no issue passes.
pub(super) fn passing_issues_filter(
    filter: &PickupFilter,
    team_key: &str,
    numbers: &[u64],
    maintainer: Option<&str>,
    project_id: Option<&str>,
) -> Result<Option<Value>> {
    let Some(passing) = passing_parts(filter, maintainer, project_id)? else {
        return Ok(None);
    };
    Ok(Some(json!({
        "team": { "key": { "eq": team_key } },
        "number": { "in": numbers },
        "state": { "type": { "nin": FINISHED_TYPES } },
        "and": passing
    })))
}

/// Returns the filter for every open issue of `team_key` that passes `filter`, its statuses included. `None` when the
/// filter names no assignee, so that no issue passes.
pub(super) fn counted_issues_filter(
    filter: &PickupFilter,
    team_key: &str,
    maintainer: Option<&str>,
    project_id: Option<&str>,
) -> Result<Option<Value>> {
    let Some(mut parts) = passing_parts(filter, maintainer, project_id)? else {
        return Ok(None);
    };
    parts.extend(status_part(filter));
    let mut counted = team_issues_filter(team_key);
    counted["and"] = parts.into();
    Ok(Some(counted))
}

/// Returns the filter for every open issue of `team_key`. Leaves out duplicates, which Linear gives a state type of their
/// own.
pub(super) fn team_issues_filter(team_key: &str) -> Value {
    json!({
        "team": { "key": { "eq": team_key } },
        "state": { "type": { "nin": CLOSED_TYPES } }
    })
}

/// Returns the filter for the issues of `team_key` with one of `numbers`, in any state.
pub(super) fn numbered_issues_filter(team_key: &str, numbers: &[u64]) -> Value {
    json!({
        "team": { "key": { "eq": team_key } },
        "number": { "in": numbers }
    })
}

/// Returns the filter for the open issues of `team_key` with one of `numbers`, at any stage.
pub(super) fn open_numbered_issues_filter(team_key: &str, numbers: &[u64]) -> Value {
    let mut filter = numbered_issues_filter(team_key, numbers);
    filter["state"] = json!({ "type": { "nin": FINISHED_TYPES } });
    filter
}

/// Returns what every issue passing `filter` matches, apart from its state, with the raw filter last. `None` when the
/// filter names no assignee.
fn passing_parts(
    filter: &PickupFilter,
    maintainer: Option<&str>,
    project_id: Option<&str>,
) -> Result<Option<Vec<Value>>> {
    let assignees = filter.assignee_terms(None, maintainer);
    if assignees.is_empty() {
        return Ok(None);
    }
    let mut parts = vec![json!({ "or": assignees.into_iter().map(assignee).collect::<Vec<_>>() })];
    parts.extend(narrowing_parts(filter, project_id));
    if let Some(raw) = filter.raw() {
        parts.push(linear_raw_filter(raw)?);
    }
    Ok(Some(parts))
}

fn status_part(filter: &PickupFilter) -> Option<Value> {
    (!filter.statuses().is_empty()).then(|| json!({ "state": { "name": { "in": filter.statuses() } } }))
}

fn narrowing_parts(filter: &PickupFilter, project_id: Option<&str>) -> Vec<Value> {
    let labels = filter.labels().iter().map(|label| json!({ "labels": { "some": { "name": { "eq": label } } } }));
    let excluded = (!filter.excluded_labels().is_empty())
        .then(|| json!({ "labels": { "every": { "name": { "nin": filter.excluded_labels() } } } }));
    let project = project_id.map(|id| json!({ "project": { "id": { "eq": id } } }));
    let priorities: Vec<u8> = filter.priorities().iter().filter_map(|priority| linear_priority(*priority)).collect();
    let priority = (!priorities.is_empty()).then(|| json!({ "priority": { "in": priorities } }));
    let creator = filter.creator().map(|user| json!({ "creator": user_match(user) }));
    labels.chain(excluded).chain(project).chain(priority).chain(creator).collect()
}

fn assignee(term: AssigneeTerm<'_>) -> Value {
    match term {
        AssigneeTerm::Daemon => json!({ "assignee": { "isMe": { "eq": true } } }),
        AssigneeTerm::Nobody => json!({ "assignee": { "null": true } }),
        AssigneeTerm::User(user) => json!({ "assignee": user_match(user) }),
    }
}

/// Matches a user by email, name or display name, since the manifest may name them by any of the three.
fn user_match(user: &str) -> Value {
    json!({ "or": [
        { "email": { "eqIgnoreCase": user } },
        { "name": { "eqIgnoreCase": user } },
        { "displayName": { "eqIgnoreCase": user } }
    ] })
}

/// Linear's number for its lowest priority.
const LOWEST_PRIORITY: u8 = 4;

/// Returns Linear's number for `priority`, where 1 is urgent and 4 is low. A position past Linear's list gets 4.
pub(super) fn linear_priority(priority: Priority) -> Option<u8> {
    match priority {
        Priority::Position(position) => {
            Some(u8::try_from(position.saturating_add(1)).map_or(LOWEST_PRIORITY, |number| number.min(LOWEST_PRIORITY)))
        }
        Priority::Unset => None,
    }
}

/// Returns the priority that Linear's `number` stands for, where 0 means none.
pub(super) fn priority_from_linear(number: u8) -> Priority {
    match number {
        1..=LOWEST_PRIORITY => Priority::Position(usize::from(number - 1)),
        _ => Priority::Unset,
    }
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::labels::Priority;
    use egregore_factory_rules::pickup::PickupFilter;
    use proptest::prelude::*;
    use serde_json::json;

    use super::{LOWEST_PRIORITY, ListedStates, linear_priority, open_issues_filter, priority_from_linear};

    const STATES: ListedStates<'static> =
        ListedStates { unclaimed: ["Queued", "Todo", "Agent Queue"], claimed: "In Progress" };

    fn user(name: &str) -> serde_json::Value {
        json!({ "or": [
            { "email": { "eqIgnoreCase": name } },
            { "name": { "eqIgnoreCase": name } },
            { "displayName": { "eqIgnoreCase": name } }
        ] })
    }

    #[test]
    fn the_default_lists_claimed_issues_and_unclaimed_ones_held_by_the_viewer_the_maintainer_or_nobody() {
        // Setup
        let pickup = PickupFilter::default();

        // Execute
        let filter = open_issues_filter(&pickup, "OPS", &STATES, Some("austin@example.com"), None).expect("filter");

        // Assert
        assert_eq!(
            filter,
            json!({ "team": { "key": { "eq": "OPS" } }, "or": [
                { "state": { "name": { "in": ["In Progress"] } } },
                { "and": [
                    { "state": { "name": { "in": ["Queued", "Todo", "Agent Queue"] } } },
                    { "or": [
                        { "assignee": { "isMe": { "eq": true } } },
                        { "assignee": user("austin@example.com") },
                        { "assignee": { "null": true } }
                    ] }
                ] }
            ] })
        );
    }

    #[test]
    fn every_setting_joins_the_unclaimed_branch_with_the_raw_filter_last() {
        // Setup
        let manifest = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n[pickup]\nassignee = [\"alice\"]\n\
                        labels = [\"agent\"]\nexclude_labels = [\"blocked\"]\nstatus = [\"Agent Queue\"]\n\
                        project = \"Factory\"\npriority = [\"Urgent\", \"Low\"]\ncreator = \"bob\"\n\
                        raw = '{\"estimate\": {\"eq\": 3}}'";
        let pickup = ProjectConfig::parse(manifest).expect("manifest").pickup_filter();

        // Execute
        let filter = open_issues_filter(&pickup, "OPS", &STATES, None, Some("proj-factory")).expect("filter");

        // Assert
        assert_eq!(
            filter["or"][1]["and"],
            json!([
                { "state": { "name": { "in": ["Queued", "Todo", "Agent Queue"] } } },
                { "state": { "name": { "in": ["Agent Queue"] } } },
                { "or": [{ "assignee": user("alice") }] },
                { "labels": { "some": { "name": { "eq": "agent" } } } },
                { "labels": { "every": { "name": { "nin": ["blocked"] } } } },
                { "project": { "id": { "eq": "proj-factory" } } },
                { "priority": { "in": [1, 4] } },
                { "creator": user("bob") },
                { "estimate": { "eq": 3 } }
            ])
        );
    }

    #[test]
    fn a_maintainer_only_filter_without_a_maintainer_lists_only_claimed_issues() {
        // Setup
        let manifest = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n[pickup]\nassignee = [\"@maintainer\"]";
        let pickup = ProjectConfig::parse(manifest).expect("manifest").pickup_filter();

        // Execute
        let filter = open_issues_filter(&pickup, "OPS", &STATES, None, None).expect("filter");

        // Assert
        assert_eq!(filter["or"], json!([{ "state": { "name": { "in": ["In Progress"] } } }]));
    }

    #[test]
    fn linears_numbers_1_to_4_are_the_positions_of_its_list_and_any_other_is_no_priority() {
        // Setup
        let numbers = [0, 1, 2, 3, 4, 5];

        // Execute
        let priorities = numbers.map(priority_from_linear);

        // Assert
        let [urgent, high, medium, low] = [0, 1, 2, 3].map(Priority::Position);
        assert_eq!(priorities, [Priority::Unset, urgent, high, medium, low, Priority::Unset]);
    }

    proptest! {
        #[test]
        fn a_priority_of_linears_list_keeps_its_number_there_and_back(number in 1..=LOWEST_PRIORITY) {
            // Execute
            let priority = priority_from_linear(number);

            // Assert
            prop_assert_eq!(linear_priority(priority), Some(number));
        }

        #[test]
        fn a_position_past_linears_list_gets_its_lowest_number(position in usize::from(LOWEST_PRIORITY)..) {
            // Execute
            let number = linear_priority(Priority::Position(position));

            // Assert
            prop_assert_eq!(number, Some(LOWEST_PRIORITY));
        }
    }
}
