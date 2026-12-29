use super::{inbox, thread};
use egregore_client::{
    Attachment, AttachmentId, AttachmentKind, AttachmentPayload, AttachmentVerdict, AuthorRole, BoardId, FileChange,
    Message, MessageId, RankedThread, RequestedFile, Seq, ThreadDetail, ThreadId, ThreadStatus, ThreadSummary, Urgency,
    VerdictKind,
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
        parent_ref: Some("acme/app#1".into()),
        created_at: 1,
        updated_at: 2,
        last_activity_at: 3,
        reply_count: 4,
        unresolved_attachments: 5,
        tags: vec!["ui".into()],
    }
}

fn ranked(id: &str, score: f64, reasons: Vec<String>) -> RankedThread {
    RankedThread { summary: summary(id), score, reasons, read_at: Some(7) }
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
            "tags": ["ui"], "created_at": 1000, "updated_at": 2000, "last_activity_at": 3000,
            "unresolved_attachments": 5, "attachments": [],
            "messages": [{ "id": "msg-1", "parent": null, "author": "operator", "author_role": "operator",
                "body": "Reply", "created_at": 6000 }],
        })
    );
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
fn a_thread_in_the_inbox_counts_its_replies_and_says_when_it_was_read() {
    // Setup
    let feed = [ranked("thr-1", 2.5, vec!["urgent".into()])];

    // Execute
    let shown = inbox(&feed);

    // Assert
    assert_eq!((&shown[0]["replies"], &shown[0]["read_at"]), (&json!(4), &json!(7000)));
}
