//! End-to-end tests for the `divining` pillar: legacy ledger migration and live UDS RPC flows.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use egregore_contracts::divining_capnp as dc;
use egregore_contracts::ids::BoardId;
use egregore_divining_domain::{
    AttachmentPayload, AuthorRole, NewAttachment, NewReply, NewThread, NewVerdict, RequestedFile, ThreadFilter,
    ThreadStatus, Urgency, VerdictKind,
};
use egregore_divining_server::{
    StoreHandle, rpc_get_thread, rpc_list_threads, rpc_post_thread, rpc_ranked_feed, rpc_reply, rpc_search_threads,
    rpc_submit_verdict, spawn_divining_uds_server,
};
use egregore_divining_store::{DiviningStore, migrate_from_legacy_ledger};
use egregore_domain::ports::{
    DecisionLinks, DecisionNotificationRecord, DeliveryStatus, IssueId, LedgerStore as _, NewDecision, RepoId,
    RequestedFile as LegacyRequestedFile, SpecReviewOutcome,
};
use egregore_ipc::rpc::connect_uds;
use egregore_ledger::SqliteLedger;
use tokio::task::LocalSet;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("eg-div-int-{label}-{}-{seq}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    dir
}

#[test]
fn migrates_real_sqlite_ledger_tables_into_divining_store_idempotently() {
    // Setup
    let dir = temp_dir("migrate");
    fs::create_dir_all(&dir).expect("create temp dir");
    let legacy_path = dir.join("egregore.db");
    let divining_path = dir.join("divining.db");
    let ledger = SqliteLedger::open(&legacy_path).expect("open legacy ledger");
    let repo = RepoId::parse("acme/widgets").expect("repo");

    let poll_id = ledger
        .record_decision(&NewDecision {
            repo: repo.clone(),
            issue: IssueId::GitHub(42),
            terminal: "t1".to_owned(),
            question: "Which cache?".to_owned(),
            why: "Need to pick".to_owned(),
            options: vec!["Memory".to_owned(), "Disk".to_owned()],
            recommendation: "Memory".to_owned(),
            context: "Latency matters".to_owned(),
            files: Vec::new(),
            links: DecisionLinks::default(),
            asked_at_epoch_secs: 1_000,
        })
        .expect("record poll");
    ledger.record_decision_answer(poll_id, "Memory", 1_050, DeliveryStatus::Delivered).expect("answer poll");
    ledger
        .record_decision_notification(&DecisionNotificationRecord {
            decision_id: poll_id,
            channel: "discord".to_owned(),
            external_channel_id: "dm-1".to_owned(),
            external_message_id: "msg-99".to_owned(),
        })
        .expect("notification");
    ledger.set_notification_cursor("discord", "dm-1", "msg-99").expect("cursor");

    let _approval_id = ledger
        .record_decision(&NewDecision {
            repo: repo.clone(),
            issue: IssueId::GitHub(43),
            terminal: "t2".to_owned(),
            question: "Approve edit?".to_owned(),
            why: String::new(),
            options: vec!["Approve".to_owned(), "Refuse".to_owned()],
            recommendation: String::new(),
            context: String::new(),
            files: vec![LegacyRequestedFile { path: "Cargo.toml".to_owned(), reason: "add dep".to_owned() }],
            links: DecisionLinks::default(),
            asked_at_epoch_secs: 1_060,
        })
        .expect("record approval");

    ledger.record_spec_review(&repo, &IssueId::GitHub(42), 1, SpecReviewOutcome::Approved, 1_100).expect("spec review");
    drop(ledger);

    // Execute
    let store = DiviningStore::open(&divining_path).expect("open divining store");
    let first = migrate_from_legacy_ledger(&legacy_path, &store).expect("first migrate");
    let second = migrate_from_legacy_ledger(&legacy_path, &store).expect("second migrate");
    let found = store.search_threads("cache", 10).expect("search");
    let open = store.list_threads(None, ThreadFilter::OpenOnly).expect("open");

    // Assert
    assert_eq!(first.decisions_migrated, 2);
    assert_eq!(first.notifications_migrated, 1);
    assert_eq!(first.cursors_migrated, 1);
    assert_eq!(first.spec_reviews_migrated, 1);

    assert_eq!(second.decisions_migrated, 0);
    assert_eq!(second.decisions_skipped, 2);
    assert_eq!(second.spec_reviews_migrated, 0);
    assert_eq!(second.spec_reviews_skipped, 1);

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].status, ThreadStatus::Resolved);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].title, "Approve edit?");

    drop(fs::remove_dir_all(&dir));
}

#[tokio::test]
async fn live_uds_server_supports_post_reply_verdict_search_and_ranking() {
    // Setup
    let dir = temp_dir("uds");
    fs::create_dir_all(&dir).expect("create temp dir");
    let sock = dir.join("divining.sock");
    let db = dir.join("divining.db");
    let handle = StoreHandle::spawn(DiviningStore::open(&db).expect("open store"));
    let local = LocalSet::new();

    // Execute
    let (after_verdict, open_after, all_after, search_hits, ranked_before) = local
        .run_until(async {
            let server = spawn_divining_uds_server(&sock, handle).expect("spawn server");
            let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");

            let posted = rpc_post_thread(
                &service,
                &NewThread {
                    id: None,
                    board_id: BoardId::parse("acme-widgets").expect("board"),
                    author_id: "servitor-7".to_owned(),
                    author_role: AuthorRole::Servitor,
                    title: "Guardrail edit request".to_owned(),
                    body: "Need to touch Cargo.toml".to_owned(),
                    urgency: Urgency::Blocking,
                    parent_ref: Some("acme/widgets#99".to_owned()),
                    attachments: vec![NewAttachment {
                        id: None,
                        payload: AttachmentPayload::FileRequest {
                            files: vec![RequestedFile {
                                path: "Cargo.toml".to_owned(),
                                reason: "add workspace crate".to_owned(),
                            }],
                        },
                    }],
                    created_at: 2_000,
                },
            )
            .await
            .expect("post");

            let ranked_before = rpc_ranked_feed(&service, None, ThreadFilter::OpenOnly, 2_010).await.expect("ranked");

            let _reply = rpc_reply(
                &service,
                &NewReply {
                    id: None,
                    thread_id: posted.summary.id.clone(),
                    parent_message_id: None,
                    author_id: "maintainer".to_owned(),
                    author_role: AuthorRole::Maintainer,
                    body: "Looks minimal".to_owned(),
                    created_at: 2_020,
                },
            )
            .await
            .expect("reply");

            let att_id = posted.attachments[0].id.clone();
            let _verdict = rpc_submit_verdict(
                &service,
                &NewVerdict {
                    attachment_id: att_id,
                    actor_id: "maintainer".to_owned(),
                    actor_role: AuthorRole::Maintainer,
                    verdict: VerdictKind::Approve,
                    choice: None,
                    note: "approved".to_owned(),
                    message_id: None,
                    resolved_at: 2_030,
                },
            )
            .await
            .expect("verdict");

            let after_verdict = rpc_get_thread(&service, &posted.summary.id).await.expect("get");
            let open_after = rpc_list_threads(&service, None, ThreadFilter::OpenOnly).await.expect("open");
            let all_after = rpc_list_threads(&service, None, ThreadFilter::All).await.expect("all");
            let search_hits = rpc_search_threads(&service, "minimal", 10).await.expect("search");

            drop(service);
            task.abort();
            drop(task.await);
            server.shutdown().await;
            (after_verdict, open_after, all_after, search_hits, ranked_before)
        })
        .await;

    // Assert
    assert_eq!(ranked_before.len(), 1);
    assert_eq!(after_verdict.summary.status, ThreadStatus::Resolved);
    assert_eq!(after_verdict.messages.len(), 1);
    assert_eq!(after_verdict.attachments[0].verdict.as_ref().map(|v| v.verdict), Some(VerdictKind::Approve));
    assert!(open_after.is_empty());
    assert_eq!(all_after.len(), 1);
    assert_eq!(search_hits.len(), 1);
    assert!(!sock.exists());

    drop(fs::remove_dir_all(&dir));
}
