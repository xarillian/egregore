//! End-to-end tests for the `divining` subsystem: legacy ledger migration and live UDS RPC flows.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use egregore_client::{
    rpc_get_thread, rpc_list_threads, rpc_post_thread, rpc_ranked_feed, rpc_reply, rpc_search_threads,
    rpc_submit_verdict,
};
use egregore_contracts::divining_capnp as dc;
use egregore_contracts::ids::BoardId;
use egregore_divining_domain::{
    AttachmentPayload, AuthorRole, NewAttachment, NewReply, NewThread, NewVerdict, ParentRef, RequestedFile,
    ThreadFilter, ThreadStatus, Urgency, VerdictKind,
};
use egregore_divining_server::{HeldAnswers, StoreHandle, spawn_divining_uds_server};
use egregore_divining_store::{DiviningStore, migrate_from_legacy_ledger};
use egregore_ipc::rpc::connect_uds;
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
    {
        let conn = rusqlite::Connection::open(&legacy_path).expect("open legacy sqlite");
        conn.execute_batch(
            "CREATE TABLE decisions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                repo TEXT NOT NULL,
                tracker_kind TEXT NOT NULL,
                issue TEXT NOT NULL,
                terminal TEXT NOT NULL,
                question TEXT NOT NULL,
                why TEXT NOT NULL DEFAULT '',
                options_json TEXT NOT NULL,
                recommendation TEXT NOT NULL,
                context TEXT NOT NULL,
                files_json TEXT NOT NULL DEFAULT '[]',
                asked_at INTEGER NOT NULL,
                answer TEXT,
                answered_at INTEGER,
                delivery TEXT
            );
            CREATE TABLE decision_notifications (
                decision_id INTEGER NOT NULL,
                channel TEXT NOT NULL,
                external_channel_id TEXT NOT NULL,
                external_message_id TEXT NOT NULL,
                PRIMARY KEY (decision_id, channel)
            );
            CREATE TABLE notification_cursors (
                channel TEXT NOT NULL,
                external_channel_id TEXT NOT NULL,
                cursor TEXT NOT NULL,
                PRIMARY KEY (channel, external_channel_id)
            );
            CREATE TABLE spec_reviews (
                repo TEXT NOT NULL,
                issue TEXT NOT NULL,
                episode INTEGER NOT NULL,
                outcome TEXT NOT NULL,
                reviewed_at INTEGER NOT NULL,
                PRIMARY KEY (repo, issue, episode)
            );
            INSERT INTO decisions (id, repo, tracker_kind, issue, terminal, question, why, options_json, recommendation, context, files_json, asked_at, answer, answered_at, delivery)
                VALUES (1, 'acme/widgets', 'github', '42', 't1', 'Which cache?', 'Need to pick', '[\"Memory\",\"Disk\"]', 'Memory', 'Latency matters', '[]', 1000, 'Memory', 1050, 'delivered');
            INSERT INTO decisions (id, repo, tracker_kind, issue, terminal, question, why, options_json, recommendation, context, files_json, asked_at)
                VALUES (2, 'acme/widgets', 'github', '43', 't2', 'Approve edit?', '', '[\"Approve\",\"Refuse\"]', '', '', '[{\"path\":\"Cargo.toml\",\"reason\":\"add dep\"}]', 1060);
            INSERT INTO decision_notifications VALUES (1, 'discord', 'dm-1', 'msg-99');
            INSERT INTO notification_cursors VALUES ('discord', 'dm-1', 'msg-99');
            INSERT INTO spec_reviews VALUES ('acme/widgets', '42', 1, 'approved', 1100);",
        )
        .expect("seed legacy sqlite");
    }

    // Execute
    let store = DiviningStore::open(&divining_path).expect("open divining store");
    let first = migrate_from_legacy_ledger(&legacy_path, &store).expect("first migrate");
    let second = migrate_from_legacy_ledger(&legacy_path, &store).expect("second migrate");
    let found = store.search_threads("cache", 10).expect("search");
    let open = store.list_threads(None, ThreadFilter::OpenOnly).expect("open");

    // Assert
    assert_eq!(first.decisions_migrated, 2);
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
            let held = HeldAnswers::new(handle.clone(), || Duration::ZERO, |_| {});
            let server = spawn_divining_uds_server(&sock, handle, held).expect("spawn server");
            let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");

            let posted = rpc_post_thread(
                &service,
                &NewThread {
                    tags: Vec::new(),
                    id: None,
                    board_id: BoardId::parse("acme-widgets").expect("board"),
                    author_id: "servitor-7".to_owned(),
                    author_role: AuthorRole::Servitor,
                    title: "Guardrail edit request".to_owned(),
                    body: "Need to touch Cargo.toml".to_owned(),
                    urgency: Urgency::Blocking,
                    parent_ref: Some(ParentRef::pull_request("acme/widgets", 99)),
                    attachments: vec![NewAttachment {
                        id: None,
                        payload: AttachmentPayload::FileRequest {
                            files: vec![RequestedFile {
                                path: "Cargo.toml".to_owned(),
                                reason: "add workspace crate".to_owned(),
                                change: None,
                            }],
                            fingerprint: None,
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
                    author_id: "operator".to_owned(),
                    author_role: AuthorRole::Operator,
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
                    actor_id: "operator".to_owned(),
                    actor_role: AuthorRole::Operator,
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
    assert_eq!(after_verdict.summary.parent_ref, Some(ParentRef::pull_request("acme/widgets", 99)));
    assert_eq!(after_verdict.messages.len(), 1);
    assert_eq!(after_verdict.attachments[0].verdict.as_ref().map(|v| v.verdict), Some(VerdictKind::Approve));
    assert!(open_after.is_empty());
    assert_eq!(all_after.len(), 1);
    assert_eq!(search_hits.len(), 1);
    assert!(!sock.exists());

    drop(fs::remove_dir_all(&dir));
}
