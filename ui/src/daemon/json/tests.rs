use super::{
    for_operator, graph, inbox, issue_change_id, issue_changes, issues_outside_queue, pull_request_change_id,
    pull_request_changes, read_archon_change_id, read_daemon_change_id, read_issue_change_id,
    read_pull_request_change_id, read_work_reaction_id, thread, work_item, work_reaction_id,
};
use egregore_client::{
    Attachment, AttachmentId, AttachmentKind, AttachmentPayload, AttachmentVerdict, AuthorRole, BoardId, Dismissal,
    EdgeCourse, FileChange, FlagState, GraphEdge, GraphHold, GraphNode, GraphProgress, GraphSnapshot, IssueActionKind,
    IssueChangeState, IssueOutsideQueue, LinesChanged, Message, MessageId, NodeMembership, NodePlacement, OperatorAsk,
    ParentKind, ParentRef, PullRequestAction, PullRequestChangeState, PullRequestHold, RankedThread, RecentIssueChange,
    RecentPullRequestChange, Reminder, RequestedFile, Seq, SpecRuling, SpecVerdict, Step, ThreadDetail, ThreadId,
    ThreadStatus, ThreadSummary, Urgency, VerdictKind, WaitsOn, WorkAgent, WorkAnswer, WorkChange, WorkCondition,
    WorkForOperator, WorkIssue, WorkItem, WorkPullRequest, WorkQuestion, WorkReactionKind, WorkReactionUndo,
    WorkReactions, WorkSpec, WorkStepChange,
};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::HashMap;

fn summary(id: &str) -> ThreadSummary {
    ThreadSummary {
        id: ThreadId::parse(id).unwrap(),
        board_id: BoardId::parse("egregore").unwrap(),
        author_id: "servitor-1".into(),
        author_role: AuthorRole::Servitor,
        title: "Title".into(),
        body: "Body".into(),
        status: ThreadStatus::Open,
        urgency: Urgency::Blocking,
        parent_ref: Some(ParentRef::issue("acme/app", "#1")),
        created_at: 1,
        updated_at: 2,
        last_activity_at: 3,
        reply_count: 4,
        unresolved_attachments: 5,
        tags: vec!["ui".into()],
    }
}

fn ranked(id: &str, score: f64, reasons: Vec<String>) -> RankedThread {
    RankedThread {
        summary: summary(id),
        score,
        reasons,
        read_at: Some(7),
        pinned: FlagState::Present,
        dismissed_at: Some(8),
        reminder: None,
    }
}

fn attachment(payload: &AttachmentPayload, verdict: Option<AttachmentVerdict>) -> Attachment {
    Attachment {
        id: AttachmentId::parse("att-1").unwrap(),
        thread_id: ThreadId::parse("thr-1").unwrap(),
        message_id: Some(MessageId::parse("msg-1").unwrap()),
        kind: payload.kind(),
        payload_json: payload.to_json().unwrap(),
        verdict,
    }
}

fn verdict() -> AttachmentVerdict {
    AttachmentVerdict {
        attachment_id: AttachmentId::parse("att-1").unwrap(),
        seq: Seq::new(8),
        actor_id: "operator".into(),
        actor_role: AuthorRole::Operator,
        verdict: VerdictKind::Choice,
        choice: Some("forks".into()),
        note: "go".into(),
        message_id: None,
        resolved_at: 9,
    }
}

/// Returns the JSON of the one attachment of a thread.
fn attached(payload: &AttachmentPayload, verdict: Option<AttachmentVerdict>, specs: &[(&str, &str)]) -> Value {
    let detail = ThreadDetail {
        summary: summary("thr-1"),
        messages: Vec::new(),
        attachments: vec![attachment(payload, verdict)],
    };
    let specs: HashMap<_, _> = specs.iter().map(|&(id, text)| (id.to_owned(), text.to_owned())).collect();
    thread(&detail, &specs).unwrap()["attachments"][0].clone()
}

fn file_request(change: Option<FileChange>) -> AttachmentPayload {
    AttachmentPayload::FileRequest {
        files: vec![RequestedFile { path: "AGENTS.md".into(), reason: "a rule".into(), change }],
        fingerprint: None,
    }
}

fn spec_draft(spec_id: &str) -> AttachmentPayload {
    AttachmentPayload::SpecDraft {
        repo: "acme/app".into(),
        issue: "#7".into(),
        episode: 1,
        spec_id: spec_id.into(),
        revision: 2,
        spec_path: "spec.md".into(),
        commit_sha: String::new(),
    }
}

#[test]
fn a_thread_in_the_inbox_has_the_time_of_its_reminder_in_milliseconds_or_none() {
    // Setup
    let reminders = [None, Some(Reminder { due_at: None }), Some(Reminder { due_at: Some(9) })];
    let feed = reminders.map(|reminder| RankedThread { reminder, ..ranked("thr-1", 1.0, Vec::new()) });

    // Execute
    let shown = inbox(&feed);

    // Assert
    let shown: Vec<_> = shown.as_array().unwrap().iter().map(|thread| thread["reminder"].clone()).collect();
    assert_eq!(shown, [Value::Null, json!({ "due_at": null }), json!({ "due_at": 9000 })]);
}

#[test]
fn a_thread_has_its_fields_and_replies_with_times_in_milliseconds() {
    // Setup
    let detail = ThreadDetail {
        summary: summary("thr-1"),
        messages: vec![Message {
            id: MessageId::parse("msg-1").unwrap(),
            thread_id: ThreadId::parse("thr-1").unwrap(),
            parent_message_id: None,
            author_id: "operator".into(),
            author_role: AuthorRole::Operator,
            body: "Reply".into(),
            created_at: 6,
        }],
        attachments: Vec::new(),
    };

    // Execute
    let shown = thread(&detail, &HashMap::new()).unwrap();

    // Assert
    assert_eq!(
        shown,
        json!({
            "id": "thr-1", "board": "egregore", "author": "servitor-1", "author_role": "servitor",
            "title": "Title", "body": "Body", "status": "open", "urgency": "blocking", "parent_ref": "acme/app#1",
            "parent_kind": "issue",
            "tags": ["ui"], "created_at": 1000, "updated_at": 2000, "last_activity_at": 3000,
            "unresolved_attachments": 5, "attachments": [],
            "messages": [{ "id": "msg-1", "parent": null, "author": "operator", "author_role": "operator",
                "body": "Reply", "created_at": 6000 }],
        })
    );
}

#[test]
fn a_thread_says_what_its_reference_names_and_null_when_that_is_unknown() {
    // Setup
    let name = String::from("acme/app#7");
    let kinds = [Some(ParentKind::Issue), Some(ParentKind::PullRequest), None];
    let references = kinds.map(|kind| Some(ParentRef { name: name.clone(), kind })).into_iter().chain([None]);

    // Execute
    let shown = references.map(|parent_ref| {
        let feed = [RankedThread {
            summary: ThreadSummary { parent_ref, ..summary("thr-1") },
            ..ranked("thr-1", 1.0, vec![])
        }];
        let thread = inbox(&feed)[0].clone();
        json!([thread["parent_ref"], thread["parent_kind"]])
    });

    // Assert
    let expected = [json!([name, "issue"]), json!([name, "pull_request"]), json!([name, null]), json!([null, null])];
    assert_eq!(shown.collect::<Vec<_>>(), expected);
}

#[test]
fn each_kind_of_attachment_has_its_fields_with_and_without_a_verdict() {
    // Setup
    let change = FileChange { before: Some("a\n".into()), after: "b\n".into() };
    let poll = AttachmentPayload::Poll {
        question: "Forks?".into(),
        why_now: "Both fit.".into(),
        options: vec!["forks".into(), "clones".into()],
        recommendation: "forks".into(),
    };
    let note = AttachmentPayload::Note { text: "Note".into(), context: "Context".into() };
    let cases = [
        (
            file_request(Some(change)),
            json!({ "files": [{ "path": "AGENTS.md", "reason": "a rule", "diff": ["@@ line 1", "-a", "+b"] }] }),
        ),
        (spec_draft("spec-1"), json!({ "repo": "acme/app", "issue": "#7", "revision": 2, "text": "# Spec" })),
        (
            poll,
            json!({ "question": "Forks?", "why_now": "Both fit.", "options": ["forks", "clones"],
                "recommendation": "forks" }),
        ),
        (note, json!({ "text": "Note", "context": "Context" })),
    ];
    let resolved = json!({ "by": "operator", "by_role": "operator", "verdict": "choice", "choice": "forks",
        "note": "go", "at": 9000 });

    for (payload, fields) in cases {
        // Execute
        let waiting = attached(&payload, None, &[("spec-1", "# Spec")]);
        let answered = attached(&payload, Some(verdict()), &[("spec-1", "# Spec")]);

        // Assert
        let mut expected = fields;
        expected["id"] = json!("att-1");
        expected["message"] = json!("msg-1");
        expected["kind"] = json!(payload.kind().as_str());
        expected["verdict"] = Value::Null;
        assert_eq!(waiting, expected);
        expected["verdict"] = resolved.clone();
        assert_eq!(answered, expected);
    }
}

#[test]
fn a_spec_draft_without_a_stored_spec_has_no_text() {
    // Setup
    let drafts = [spec_draft(""), spec_draft("spec-9")];

    for draft in drafts {
        // Execute
        let shown = attached(&draft, None, &[("spec-1", "# Spec")]);

        // Assert
        assert_eq!(shown["text"], Value::Null);
    }
}

#[test]
fn a_file_request_without_content_has_no_diff() {
    // Setup
    let request = file_request(None);

    // Execute
    let shown = attached(&request, None, &[]);

    // Assert
    assert_eq!(shown["files"][0]["diff"], Value::Null);
}

#[test]
fn a_stored_attachment_that_does_not_decode_is_an_error() {
    // Setup
    let mut stored = attachment(&file_request(None), None);
    stored.kind = AttachmentKind::Note;
    let detail = ThreadDetail { summary: summary("thr-1"), messages: Vec::new(), attachments: vec![stored] };

    // Execute
    let shown = thread(&detail, &HashMap::new());

    // Assert
    assert!(shown.is_err());
}

proptest! {
    #[test]
    fn the_inbox_keeps_the_ranked_order_whatever_the_scores_and_reasons_say(
        threads in prop::collection::vec(("[a-z]{1,8}", any::<f64>(), any::<f64>(), ".{0,12}"), 0..8),
    ) {
        // Setup
        let feed: Vec<_> = threads.iter().map(|(id, score, ..)| ranked(id, *score, Vec::new())).collect();
        let rescored: Vec<_> =
            threads.iter().map(|(id, _, score, reason)| ranked(id, *score, vec![reason.clone()])).collect();

        // Execute
        let shown = inbox(&feed);
        let shown_again = inbox(&rescored);

        // Assert
        let ids: Vec<&str> = shown.as_array().unwrap().iter().filter_map(|thread| thread["id"].as_str()).collect();
        prop_assert_eq!(ids, threads.iter().map(|(id, ..)| id.as_str()).collect::<Vec<_>>());
        prop_assert_eq!(shown, shown_again);
    }
}

#[test]
fn a_thread_in_the_inbox_counts_its_replies_and_says_when_it_was_read_pinned_and_dismissed() {
    // Setup
    let feed = [ranked("thr-1", 2.5, vec!["urgent".into()])];

    // Execute
    let shown = inbox(&feed);

    // Assert
    assert_eq!((&shown[0]["replies"], &shown[0]["read_at"]), (&json!(4), &json!(7000)));
    assert_eq!((&shown[0]["pinned"], &shown[0]["dismissed_at"]), (&json!(true), &json!(8000)));
}

#[test]
fn a_work_item_has_its_issue_and_parts_side_by_side_with_times_in_milliseconds() {
    // Setup
    let item = WorkItem {
        issue: WorkIssue {
            id: "acme/app#4".into(),
            project: "acme/app".into(),
            issue: "#4".into(),
            unique_key: true,
            title: None,
            priority: Some("p1".into()),
            step: Step::SpecReview,
            conditions: vec![WorkCondition {
                name: "ci".into(),
                reason: "CI".into(),
                waits_on: WaitsOn::Egregore,
                until: Some(2),
            }],
            url: Some("https://example.com/4".into()),
            labels: vec!["bug".into(), "p1".into()],
            actions: vec![IssueActionKind::Pause, IssueActionKind::Hold],
        },
        pull_request: Some(WorkPullRequest { number: 7, url: "https://example.com/pull/7".into() }),
        agents: vec![WorkAgent {
            name: "scribe".into(),
            terminal: "t5".into(),
            stage: Some("spec".into()),
            harness: "claude".into(),
            model: None,
        }],
        spec: Some(WorkSpec {
            revision: 2,
            author: "scribe".into(),
            text: "# Spec".into(),
            created_at: 3,
            ruling: Some(SpecRuling {
                verdict: SpecVerdict::Denied,
                by: "operator".into(),
                reason: "No tests".into(),
                at: 4,
            }),
        }),
        questions: vec![WorkQuestion {
            id: "q-1".into(),
            agent: "scribe".into(),
            question: "Forks?".into(),
            why: "Both fit.".into(),
            thread: None,
            asked_at: 4,
            answer: Some(WorkAnswer { by: "operator".into(), text: "Forks.".into(), at: 5 }),
        }],
        history: vec![WorkChange {
            id: 9,
            at: 6,
            subject: "#4".into(),
            field: "wait".into(),
            old: None,
            new: Some("CI".into()),
            reason: None,
        }],
        steps: vec![
            WorkStepChange { step: Step::Spec, at: 7, waited_on: None },
            WorkStepChange { step: Step::SpecReview, at: 8, waited_on: Some(WaitsOn::Agent) },
        ],
    };

    // Execute
    let shown = work_item(&item);

    // Assert
    assert_eq!(
        shown,
        json!({
            "id": "acme/app#4", "project": "acme/app", "issue": "#4", "unique_key": true, "title": null, "priority": "p1",
            "step": "spec_review", "url": "https://example.com/4", "labels": ["bug", "p1"], "actions": ["pause", "hold"],
            "conditions": [{ "name": "ci", "reason": "CI", "waits_on": "egregore", "until": 2000 }],
            "pull_request": { "number": 7, "url": "https://example.com/pull/7" },
            "agents": [{ "name": "scribe", "terminal": "t5", "stage": "spec", "harness": "claude", "model": null }],
            "spec": { "revision": 2, "author": "scribe", "text": "# Spec", "created_at": 3000,
                "ruling": { "verdict": "denied", "by": "operator", "reason": "No tests", "at": 4000 } },
            "questions": [{ "id": "q-1", "agent": "scribe", "question": "Forks?", "why": "Both fit.", "thread": null,
                "asked_at": 4000, "answer": { "by": "operator", "text": "Forks.", "at": 5000 } }],
            "history": [{ "id": 9, "at": 6000, "subject": "#4", "field": "wait", "old": null, "new": "CI",
                "reason": null }],
            "steps": [{ "step": "spec", "at": 7000, "waited_on": null },
                { "step": "spec_review", "at": 8000, "waited_on": "agent" }],
        })
    );
}

fn node(key: &str, hold: GraphHold) -> GraphNode {
    GraphNode {
        key: key.into(),
        label: key.into(),
        title: "Title".into(),
        status: "Ready".into(),
        progress: GraphProgress::NotStarted,
        membership: NodeMembership::Outside,
        column: 1,
        row: 2,
        placement: NodePlacement::Loose,
        hold,
        holds_up: vec!["#2".into()],
        url: None,
    }
}

#[test]
fn a_graph_names_the_issues_of_each_edge_and_hold_by_key() {
    // Setup
    let snapshot = GraphSnapshot {
        project: "acme/app".into(),
        nodes: vec![node("#1", GraphHold::Free), node("#2", GraphHold::WaitsOn(vec!["#1".into()]))],
        edges: vec![GraphEdge { from_index: 0, to_index: 1, course: EdgeCourse::Cycle }],
        finished_note: String::new(),
    };

    // Execute
    let shown = graph(&snapshot);

    // Assert
    assert_eq!(shown["edges"], json!([{ "from": "#1", "to": "#2", "cycle": true }]));
    assert_eq!(shown["issues"][0]["hold"], json!({ "kind": "free", "keys": [] }));
    assert_eq!(
        shown["issues"][1],
        json!({
            "key": "#2", "title": "Title", "status": "Ready", "progress": "not_started", "outside": true,
            "hold": { "kind": "waits_on", "keys": ["#1"] }, "holds_up": ["#2"], "url": null,
            "column": 1, "row": 2, "loose": true,
        })
    );
}

#[test]
fn work_for_the_operator_names_its_hold_size_and_reactions_and_leaves_out_what_an_issue_has_none_of() {
    // Setup
    let undo = WorkReactionUndo { id: 7, kind: WorkReactionKind::Pin, undo_until_ms: 9_000, undo_ms: 8_000 };
    let size = Some(LinesChanged { added: 1204, removed: 86 });
    let held = WorkForOperator {
        id: "pull_request:acme/app#12".into(),
        project: "acme/app".into(),
        key: "#12".into(),
        title: "Split the store".into(),
        url: Some("https://github.com/acme/app/pull/12".into()),
        ask: OperatorAsk::HeldPullRequest { hold: PullRequestHold::ReviewTriage, size },
        reasons: vec!["Too large".into()],
        revision: "abc".into(),
        reactions: WorkReactions { pinned: true, dismissal: Dismissal::None, undo: Some(undo) },
        issue: Some("acme/app#7".into()),
    };
    let unsized_hold = OperatorAsk::HeldPullRequest { hold: PullRequestHold::AwaitsReapproval, size: None };
    let reapproval = WorkForOperator { ask: unsized_hold, ..held.clone() };
    let reactions = WorkReactions { pinned: false, dismissal: Dismissal::Standing, undo: None };
    let issue = WorkForOperator { ask: OperatorAsk::UnderSpecifiedIssue, url: None, reactions, ..held.clone() };
    let by_operator = OperatorAsk::HeldPullRequest { hold: PullRequestHold::Operator, size: None };
    let own_hold = WorkForOperator { ask: by_operator, issue: None, ..held.clone() };

    // Execute
    let read = for_operator(&[held, reapproval, issue, own_hold]);

    // Assert
    assert_eq!(
        read[0],
        json!({
            "id": "pull_request:acme/app#12", "kind": "held_pull_request", "project": "acme/app", "key": "#12",
            "title": "Split the store", "url": "https://github.com/acme/app/pull/12", "hold": "review_triage",
            "reasons": ["Too large"], "size": { "added": 1204, "removed": 86 }, "revision": "abc", "pinned": true,
            "dismissed": false,
            "undo": { "id": "work-7", "action": "pin", "undo_until": 9_000, "undo_ms": 8_000 },
            "issue": "acme/app#7",
        })
    );
    assert_eq!((&read[1]["hold"], &read[1]["size"]), (&json!("awaits_reapproval"), &Value::Null));
    assert_eq!((&read[3]["hold"], &read[3]["issue"]), (&json!("operator"), &Value::Null));
    assert_eq!(read[2]["kind"], "under_specified_issue");
    assert_eq!(["hold", "size", "url", "undo"].map(|field| &read[2][field]), [&Value::Null; 4]);
    assert_eq!((&read[2]["pinned"], &read[2]["dismissed"]), (&json!(false), &json!(true)));
}

#[test]
fn a_change_of_an_issue_names_the_function_that_made_it_and_where_it_stands() {
    // Setup
    let change = RecentIssueChange {
        id: 3,
        work: "acme/app#4".into(),
        project: "acme/app".into(),
        issue: "#4".into(),
        action: IssueActionKind::AddToQueue,
        undo_until_ms: 9_000,
        undo_ms: 8_000,
        state: IssueChangeState::Applied,
    };
    let started =
        RecentIssueChange { action: IssueActionKind::Start, state: IssueChangeState::NotApplied, ..change.clone() };

    // Execute
    let read = issue_changes(&[change, started]);

    // Assert
    assert_eq!(
        read[0],
        json!({
            "id": "issue-3", "work": "acme/app#4", "project": "acme/app", "issue": "#4", "action": "addToQueue",
            "state": "applied", "undo_until": 9_000, "undo_ms": 8_000,
        })
    );
    assert_eq!((&read[1]["action"], &read[1]["state"]), (&json!("start"), &json!("not_applied")));
}

#[test]
fn a_change_of_a_pull_request_names_the_function_that_made_it_and_why_it_was_not_applied() {
    // Setup
    let approval = RecentPullRequestChange {
        id: 3,
        work: "pull_request:acme/app#12".into(),
        project: "acme/app".into(),
        pull_request: "#12".into(),
        issue: Some("#4".into()),
        action: PullRequestAction::Approve,
        undo_until_ms: 9_000,
        undo_ms: 8_000,
        state: PullRequestChangeState::NotApplied { reason: "The forge refused it.".into() },
    };
    let states = [PullRequestChangeState::Waiting, PullRequestChangeState::Applying, PullRequestChangeState::Applied];
    let sent_back = states.map(|state| RecentPullRequestChange {
        issue: None,
        action: PullRequestAction::SendBack,
        state,
        ..approval.clone()
    });

    // Execute
    let refused = pull_request_changes(&[approval]);
    let sent_back = pull_request_changes(&sent_back);

    // Assert
    assert_eq!(
        refused,
        json!([{
            "id": "pull-request-3", "work": "pull_request:acme/app#12", "project": "acme/app", "pull_request": "#12",
            "issue": "#4", "action": "approvePullRequest", "state": "not_applied", "reason": "The forge refused it.",
            "undo_until": 9_000, "undo_ms": 8_000,
        }])
    );
    let shown = [0, 1, 2].map(|at| {
        let change = &sent_back[at];
        (&change["action"], &change["state"], &change["reason"], &change["issue"])
    });
    let expected = ["waiting", "applying", "applied"].map(|state| (json!("sendBackPullRequest"), json!(state)));
    assert_eq!(shown, expected.each_ref().map(|(action, state)| (action, state, &Value::Null, &Value::Null)));
}

#[test]
fn an_issue_outside_the_queue_says_whether_the_operator_removed_it() {
    // Setup
    let outside = IssueOutsideQueue {
        id: "acme/app#4".into(),
        project: "acme/app".into(),
        issue: "#4".into(),
        title: "Split the store".into(),
        is_removed: true,
    };

    // Execute
    let read = issues_outside_queue(&[outside]);

    // Assert
    let expected = json!({ "id": "acme/app#4", "project": "acme/app", "issue": "#4", "title": "Split the store", "is_removed": true });
    assert_eq!(read, json!([expected]));
}

proptest! {
    #[test]
    fn the_undo_id_of_a_reaction_to_work_reads_back_and_is_no_other_kind_of_id(id: u64) {
        let written = work_reaction_id(id);

        prop_assert_eq!(read_work_reaction_id(&written), Some(id));
        prop_assert_eq!(read_daemon_change_id(&written), None);
        prop_assert_eq!(read_work_reaction_id(&id.to_string()), None);
    }

    #[test]
    fn the_undo_id_of_a_change_of_an_issue_reads_back_and_is_no_other_kind_of_id(id: u64) {
        let written = issue_change_id(id);

        prop_assert_eq!(read_issue_change_id(&written), Some(id));
        prop_assert_eq!((read_daemon_change_id(&written), read_archon_change_id(&written)), (None, None));
        prop_assert_eq!((read_work_reaction_id(&written), written.parse::<u64>().ok()), (None, None));
        prop_assert_eq!(read_issue_change_id(&work_reaction_id(id)), None);
    }

    #[test]
    fn the_undo_id_of_a_change_of_a_pull_request_reads_back_and_is_no_other_kind_of_id(id: u64) {
        let written = pull_request_change_id(id);

        prop_assert_eq!(read_pull_request_change_id(&written), Some(id));
        prop_assert_eq!((read_daemon_change_id(&written), read_archon_change_id(&written)), (None, None));
        prop_assert_eq!((read_work_reaction_id(&written), read_issue_change_id(&written)), (None, None));
        prop_assert_eq!((written.parse::<u64>().ok(), read_pull_request_change_id(&issue_change_id(id))), (None, None));
    }
}
