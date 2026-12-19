use egregore_factory_rules::ports::Mergeability;

use super::GitLabOpenMr;

fn mergeability(merge_status: &str, detailed_merge_status: &str) -> Mergeability {
    let mr: GitLabOpenMr = serde_json::from_value(serde_json::json!({
        "iid": 7,
        "title": "Seven",
        "sha": "sha-7",
        "source_branch": "egregore/issue-7",
        "merge_status": merge_status,
        "detailed_merge_status": detailed_merge_status,
    }))
    .expect("merge request");
    mr.mergeability()
}

#[test]
fn a_merge_request_waiting_on_the_maintainer_reads_as_blocked() {
    for status in ["not_approved", "draft_status", "blocked_status", "requested_changes"] {
        assert_eq!(mergeability("can_be_merged", status), Mergeability::Blocked, "{status}");
    }
}

#[test]
fn a_merge_request_the_daemon_can_bring_up_to_date_reads_as_clean() {
    for status in ["mergeable", "need_rebase", "ci_must_pass", "discussions_not_resolved"] {
        assert_eq!(mergeability("can_be_merged", status), Mergeability::Clean, "{status}");
    }
}
