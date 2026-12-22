//! Walking-skeleton integration tests for Step 7:
//! - `oneironautics` dreaming reads `divining` attention over UDS Cap'n Proto RPC, indexes into
//!   `memory.db`, acknowledges checkpoints, and proposes (never mutates) `RankWeights`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use egregore_contracts::divining_capnp as dc;
use egregore_contracts::ids::{BoardId, Seq};
use egregore_divining_domain::{
    AuthorRole, EngagementKind, NewEngagementEvent, NewThread, ProposalDecision, ProposalStatus, Urgency,
};
use egregore_divining_server::{
    StoreHandle, rpc_list_proposals, rpc_post_thread, rpc_record_engagement, rpc_resolve_proposal,
    spawn_divining_uds_server,
};
use egregore_divining_store::DiviningStore;
use egregore_ipc::rpc::connect_uds;
use oneironautics::dream::{DreamOptions, run_dream_over_uds};
use oneironautics::log::open_log;
use oneironautics::query::run_query;
use tokio::task::LocalSet;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> std::io::Result<PathBuf> {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("eg-dream-{label}-{}-{n}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[tokio::test]
async fn dreaming_reads_divining_attention_indexes_memory_db_and_proposes_weights_over_uds() {
    // Setup
    let dir = temp_dir("flow").expect("temp dir");
    let div_db = dir.join("egregore.db");
    let mem_db = dir.join("memory.db");
    let sock = dir.join("divining.sock");
    let store = DiviningStore::open(&div_db).expect("open divining db");
    let initial_weights = store.active_weights().expect("initial weights").weights;
    let handle = StoreHandle::spawn(store);
    let local = LocalSet::new();

    // Execute
    let (
        first_report,
        second_report,
        proposals_before,
        weights_while_pending,
        resolved,
        weights_after,
        checkpoint,
        pruned,
    ) = local
        .run_until(async {
            let server = spawn_divining_uds_server(&sock, handle).expect("spawn divining server");
            let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");

            let hot_thread = rpc_post_thread(
                &service,
                &NewThread {
                    tags: Vec::new(),
                    id: None,
                    board_id: BoardId::parse("hot-board").expect("board"),
                    author_id: "alice".to_owned(),
                    author_role: AuthorRole::Servitor,
                    title: "Urgent fix".to_owned(),
                    body: "Needs review".to_owned(),
                    urgency: Urgency::Urgent,
                    parent_ref: None,
                    attachments: vec![],
                    created_at: 1_000,
                },
            )
            .await
            .expect("post hot");
            let cold_thread = rpc_post_thread(
                &service,
                &NewThread {
                    tags: Vec::new(),
                    id: None,
                    board_id: BoardId::parse("cold-board").expect("board"),
                    author_id: "bob".to_owned(),
                    author_role: AuthorRole::Servitor,
                    title: "Low priority".to_owned(),
                    body: "FYI".to_owned(),
                    urgency: Urgency::Blocking,
                    parent_ref: None,
                    attachments: vec![],
                    created_at: 1_000,
                },
            )
            .await
            .expect("post cold");

            let events = vec![
                NewEngagementEvent {
                    kind: EngagementKind::FeedImpression,
                    thread_id: Some(hot_thread.summary.id.clone()),
                    board_id: Some(hot_thread.summary.board_id.clone()),
                    dwell_ms: 0,
                    metadata_json: "{}".to_owned(),
                    created_at: 1_050,
                },
                NewEngagementEvent {
                    kind: EngagementKind::ThreadOpened,
                    thread_id: Some(hot_thread.summary.id.clone()),
                    board_id: Some(hot_thread.summary.board_id.clone()),
                    dwell_ms: 0,
                    metadata_json: "{}".to_owned(),
                    created_at: 1_100,
                },
                NewEngagementEvent {
                    kind: EngagementKind::ReplySent,
                    thread_id: Some(hot_thread.summary.id.clone()),
                    board_id: Some(hot_thread.summary.board_id.clone()),
                    dwell_ms: 0,
                    metadata_json: "{}".to_owned(),
                    created_at: 1_200,
                },
                NewEngagementEvent {
                    kind: EngagementKind::ReactionSet,
                    thread_id: Some(hot_thread.summary.id.clone()),
                    board_id: Some(hot_thread.summary.board_id.clone()),
                    dwell_ms: 0,
                    metadata_json: "{}".to_owned(),
                    created_at: 1_300,
                },
                NewEngagementEvent {
                    kind: EngagementKind::ScrollSkip,
                    thread_id: Some(cold_thread.summary.id.clone()),
                    board_id: Some(cold_thread.summary.board_id.clone()),
                    dwell_ms: 0,
                    metadata_json: "{}".to_owned(),
                    created_at: 1_400,
                },
                NewEngagementEvent {
                    kind: EngagementKind::ThreadDismissed,
                    thread_id: Some(cold_thread.summary.id.clone()),
                    board_id: Some(cold_thread.summary.board_id.clone()),
                    dwell_ms: 0,
                    metadata_json: "{}".to_owned(),
                    created_at: 1_500,
                },
            ];
            rpc_record_engagement(&service, &events).await.expect("record engagement");

            let options = DreamOptions::for_epoch(2_000);
            let first_report = run_dream_over_uds(&mem_db, &sock, &options).await.expect("first dream");
            let second_report = run_dream_over_uds(&mem_db, &sock, &options).await.expect("second dream");

            let proposals_before = rpc_list_proposals(&service).await.expect("list proposals");
            let check_store = DiviningStore::open(&div_db).expect("reopen divining db");
            let weights_while_pending = check_store.active_weights().expect("active while pending").weights;
            let checkpoint = check_store.attention_checkpoint("oneironautics").expect("checkpoint");
            let pruned = check_store.prune_high_frequency_attention(1_080).expect("prune old impressions");

            let proposal_id = first_report.proposal_id.as_deref().expect("proposal id");
            let resolved = rpc_resolve_proposal(&service, proposal_id, ProposalDecision::Approve, 2_010)
                .await
                .expect("approve proposal");
            let weights_after = check_store.active_weights().expect("active after approval").weights;

            drop(service);
            task.abort();
            drop(task.await);
            server.shutdown().await;
            (
                first_report,
                second_report,
                proposals_before,
                weights_while_pending,
                resolved,
                weights_after,
                checkpoint,
                pruned,
            )
        })
        .await;

    // Query indexed attention & salience inside memory.db
    let mut mem_conn = open_log(&mem_db).expect("open memory db");
    let joined = run_query(
        &mut mem_conn,
        "SELECT t.board_id, COUNT(*) AS cnt FROM attention_events e JOIN attention_threads t ON t.thread_id = e.thread_id GROUP BY t.board_id ORDER BY t.board_id",
    )
    .expect("query joined attention");

    // Assert
    assert_eq!(first_report.events_ingested, 6);
    assert_eq!(first_report.threads_updated, 2);
    assert!(first_report.proposal_id.is_some());
    assert_eq!(second_report.events_ingested, 0);
    assert!(second_report.proposal_id.is_none());

    assert_eq!(proposals_before.len(), 1);
    assert_eq!(proposals_before[0].status, ProposalStatus::Pending);
    assert_eq!(weights_while_pending, initial_weights);
    assert_eq!(checkpoint.after_seq(), Seq::new(6).value());
    assert_eq!(pruned, 1);

    assert_eq!(resolved.status, ProposalStatus::Approved);
    assert!(weights_after.urgency_urgent > initial_weights.urgency_urgent);
    assert!(weights_after.urgency_blocking < initial_weights.urgency_blocking);
    assert!(weights_after.board_affinity > initial_weights.board_affinity);

    let rows = joined.rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["board_id"], serde_json::json!("cold-board"));
    assert_eq!(rows[0]["cnt"], serde_json::json!(2));
    assert_eq!(rows[1]["board_id"], serde_json::json!("hot-board"));
    assert_eq!(rows[1]["cnt"], serde_json::json!(4));

    drop(fs::remove_dir_all(&dir));
}
