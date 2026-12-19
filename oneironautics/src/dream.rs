//! Dreaming pipeline reading `divining` attention logs over Cap'n Proto RPC into `memory.db`
//! and proposing damped rank weight updates via `RankWeightProposer`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use egregore_contracts::divining_capnp as dc;
use egregore_contracts::ids::{Cursor, Seq, ThreadId};
use egregore_contracts::wire::{write_cursor, write_seq, write_thread_id};
use egregore_ipc::rpc::connect_uds;
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use serde::Serialize;

use crate::error::{Error, Result};
use crate::log::open_log;
use crate::salience::{
    AttentionEvent, AttentionThread, EngagementKind, RankWeights, SalienceConfig, SalienceSignal, compute_salience,
    derive_weight_proposal,
};
use crate::time::format_epoch_secs;

/// Watermark source key storing the highest ingested `divining` attention sequence number.
pub const ATTENTION_WATERMARK_SOURCE: &str = "divining:attention";
/// Default checkpoint consumer name passed to `AttentionLogReader::ackCheckpoint`.
pub const DEFAULT_CONSUMER_ID: &str = "oneironautics";
/// Default proposer identifier passed to `RankWeightProposer::proposeWeights`.
pub const DEFAULT_PROPOSER_ID: &str = "oneironautics";
/// Default page size when reading `AttentionLogReader::readSince`.
pub const DEFAULT_BATCH_LIMIT: u32 = 256;
/// Default number of recent attention events included when computing salience signals.
pub const DEFAULT_ANALYSIS_WINDOW: usize = 2_000;

/// Controls whether a dreaming pass writes to `memory.db` and calls RPC mutations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DreamMode {
    Apply,
    DryRun,
}

/// Configuration for a single dreaming pass.
#[derive(Debug, Clone)]
pub struct DreamOptions {
    pub consumer: String,
    pub proposer_id: String,
    pub batch_limit: u32,
    pub analysis_window: usize,
    pub salience: SalienceConfig,
    pub mode: DreamMode,
    pub now_epoch_secs: u64,
}

impl DreamOptions {
    /// Builds default dreaming options stamped at `now_epoch_secs`.
    #[must_use]
    pub fn for_epoch(now_epoch_secs: u64) -> Self {
        Self {
            consumer: DEFAULT_CONSUMER_ID.to_owned(),
            proposer_id: DEFAULT_PROPOSER_ID.to_owned(),
            batch_limit: DEFAULT_BATCH_LIMIT,
            analysis_window: DEFAULT_ANALYSIS_WINDOW,
            salience: SalienceConfig::default(),
            mode: DreamMode::Apply,
            now_epoch_secs,
        }
    }
}

/// Persisted record of a completed dreaming run in `dream_runs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamRun {
    pub id: i64,
    pub ran_at: String,
    pub from_seq: u64,
    pub to_seq: u64,
    pub events_ingested: i64,
    pub proposal_id: Option<String>,
    pub rationale: Option<String>,
}

/// Summary returned by [`run_dream_cycle`] and [`run_dream_over_uds`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DreamReport {
    pub from_seq: u64,
    pub to_seq: u64,
    pub events_ingested: usize,
    pub threads_updated: usize,
    pub signals_updated: usize,
    pub proposal_id: Option<String>,
    pub rationale: Option<String>,
    pub dry_run: bool,
}

/// Returns the last ingested `divining:attention` sequence number stored in `watermarks`.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn attention_cursor(conn: &Connection) -> Result<u64> {
    let raw: Option<i64> = conn
        .query_row("SELECT offset FROM watermarks WHERE source = ?1", [ATTENTION_WATERMARK_SOURCE], |r| r.get(0))
        .optional()?;
    raw.map_or(Ok(0), |v| {
        u64::try_from(v).map_err(|err| Error::Validation(format!("negative watermark offset: {err}")))
    })
}

/// Returns the highest `to_seq` recorded for a dream run that submitted a weight proposal.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn last_proposed_seq(conn: &Connection) -> Result<u64> {
    let raw: Option<i64> =
        conn.query_row("SELECT MAX(to_seq) FROM dream_runs WHERE proposal_id IS NOT NULL", [], |r| r.get(0))?;
    raw.map_or(Ok(0), |v| {
        u64::try_from(v).map_err(|err| Error::Validation(format!("negative dream_runs.to_seq: {err}")))
    })
}

/// Upserts `threads`, inserts `events` idempotently, and advances the `divining:attention` watermark
/// inside a single `IMMEDIATE` transaction. Returns the number of newly inserted event rows.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] or [`Error::Validation`] if conversion or SQLite writes fail.
pub fn store_attention_batch(
    conn: &mut Connection,
    events: &[AttentionEvent],
    threads: &[AttentionThread],
    now_iso: &str,
) -> Result<usize> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    {
        let mut upsert_thread = tx.prepare(
            "INSERT INTO attention_threads (
                 thread_id, board_id, author_id, author_role, title, status, urgency,
                 parent_ref, reply_count, unresolved_attachments, last_activity_at, fetched_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(thread_id) DO UPDATE SET
                 board_id = excluded.board_id,
                 author_id = excluded.author_id,
                 author_role = excluded.author_role,
                 title = excluded.title,
                 status = excluded.status,
                 urgency = excluded.urgency,
                 parent_ref = excluded.parent_ref,
                 reply_count = excluded.reply_count,
                 unresolved_attachments = excluded.unresolved_attachments,
                 last_activity_at = excluded.last_activity_at,
                 fetched_at = excluded.fetched_at",
        )?;
        for t in threads {
            upsert_thread.execute(params![
                t.thread_id,
                t.board_id,
                t.author_id,
                t.author_role,
                t.title,
                t.status,
                t.urgency,
                t.parent_ref,
                i64::from(t.reply_count),
                i64::from(t.unresolved_attachments),
                to_i64(t.last_activity_at, "last_activity_at")?,
                now_iso,
            ])?;
        }
    }

    let mut inserted = 0_usize;
    let mut max_seq = 0_u64;
    {
        let mut insert_event = tx.prepare(
            "INSERT OR IGNORE INTO attention_events (
                 seq, kind, thread_id, board_id, dwell_ms, metadata_json, created_at, at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for ev in events {
            let at = format_epoch_secs(to_i64(ev.created_at, "created_at")?)?;
            let changed = insert_event.execute(params![
                to_i64(ev.seq, "seq")?,
                ev.kind.as_str(),
                ev.thread_id,
                ev.board_id,
                to_i64(ev.dwell_ms, "dwell_ms")?,
                ev.metadata_json,
                to_i64(ev.created_at, "created_at")?,
                at,
            ])?;
            inserted = inserted.saturating_add(changed);
            max_seq = max_seq.max(ev.seq);
        }
    }

    if max_seq > 0 {
        tx.execute(
            "INSERT INTO watermarks (source, offset) VALUES (?1, ?2)
             ON CONFLICT(source) DO UPDATE SET offset = MAX(watermarks.offset, excluded.offset)",
            params![ATTENTION_WATERMARK_SOURCE, to_i64(max_seq, "watermark offset")?],
        )?;
    }

    tx.commit()?;
    Ok(inserted)
}

/// Loads up to `limit` most recent attention events (returned in ascending `seq` order) along with
/// all cached `attention_threads` referenced by them.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] or [`Error::Validation`] if rows are unreadable or malformed.
pub fn load_recent_attention(
    conn: &Connection,
    limit: usize,
) -> Result<(Vec<AttentionEvent>, BTreeMap<String, AttentionThread>)> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut events = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT seq, kind, thread_id, board_id, dwell_ms, metadata_json, created_at
             FROM attention_events
             ORDER BY seq DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit_i], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })?;
        for row in rows {
            let (raw_seq, raw_kind, thread_id, board_id, raw_dwell, metadata_json, raw_created) = row?;
            events.push(AttentionEvent {
                seq: to_u64(raw_seq, "seq")?,
                kind: EngagementKind::parse(&raw_kind)?,
                thread_id,
                board_id,
                dwell_ms: to_u64(raw_dwell, "dwell_ms")?,
                metadata_json,
                created_at: to_u64(raw_created, "created_at")?,
            });
        }
    }
    events.reverse();

    let mut threads = BTreeMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT thread_id, board_id, author_id, author_role, title, status, urgency,
                    parent_ref, reply_count, unresolved_attachments, last_activity_at
             FROM attention_threads",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
            ))
        })?;
        for row in rows {
            let (
                thread_id,
                board_id,
                author_id,
                author_role,
                title,
                status,
                urgency,
                parent_ref,
                reply_count,
                unresolved_attachments,
                last_activity_at,
            ) = row?;
            threads.insert(
                thread_id.clone(),
                AttentionThread {
                    thread_id,
                    board_id,
                    author_id,
                    author_role,
                    title,
                    status,
                    urgency,
                    parent_ref,
                    reply_count: u32::try_from(reply_count).unwrap_or(0),
                    unresolved_attachments: u32::try_from(unresolved_attachments).unwrap_or(0),
                    last_activity_at: to_u64(last_activity_at, "last_activity_at")?,
                },
            );
        }
    }
    Ok((events, threads))
}

/// Replaces the `salience_signals` table atomically with `signals`.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if the transaction fails.
pub fn replace_salience_signals(conn: &mut Connection, signals: &[SalienceSignal]) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM salience_signals", [])?;
    {
        let mut insert = tx.prepare(
            "INSERT INTO salience_signals (
                 dimension, target, opens, replies, reactions, skips, dismissals, snoozes,
                 dwell_ms, impressions, score, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?;
        for s in signals {
            insert.execute(params![
                s.dimension,
                s.target,
                s.opens,
                s.replies,
                s.reactions,
                s.skips,
                s.dismissals,
                s.snoozes,
                s.dwell_ms,
                s.impressions,
                s.score,
                s.updated_at,
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Lists persisted salience signals optionally filtered by `dimension`, ordered by score descending.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn list_salience_signals(conn: &Connection, dimension: Option<&str>, limit: usize) -> Result<Vec<SalienceSignal>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT dimension, target, opens, replies, reactions, skips, dismissals, snoozes,
                dwell_ms, impressions, score, updated_at
         FROM salience_signals
         WHERE (?1 IS NULL OR dimension = ?1)
         ORDER BY dimension ASC, score DESC, target ASC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![dimension, limit_i], |r| {
        Ok(SalienceSignal {
            dimension: r.get(0)?,
            target: r.get(1)?,
            opens: r.get(2)?,
            replies: r.get(3)?,
            reactions: r.get(4)?,
            skips: r.get(5)?,
            dismissals: r.get(6)?,
            snoozes: r.get(7)?,
            dwell_ms: r.get(8)?,
            impressions: r.get(9)?,
            score: r.get(10)?,
            updated_at: r.get(11)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Appends a record to `dream_runs` and returns its row ID.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] or [`Error::Validation`] if conversion or insertion fails.
pub fn record_dream_run(
    conn: &Connection,
    ran_at: &str,
    from_seq: u64,
    to_seq: u64,
    events_ingested: usize,
    proposal_id: Option<&str>,
    rationale: Option<&str>,
) -> Result<i64> {
    let id: i64 = conn.query_row(
        "INSERT INTO dream_runs (ran_at, from_seq, to_seq, events_ingested, proposal_id, rationale)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         RETURNING id",
        params![
            ran_at,
            to_i64(from_seq, "from_seq")?,
            to_i64(to_seq, "to_seq")?,
            i64::try_from(events_ingested).unwrap_or(i64::MAX),
            proposal_id,
            rationale,
        ],
        |r| r.get(0),
    )?;
    Ok(id)
}

/// Lists the most recent `dream_runs` entries, newest first.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] or [`Error::Validation`] if querying or conversion fails.
pub fn recent_dream_runs(conn: &Connection, limit: usize) -> Result<Vec<DreamRun>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT id, ran_at, from_seq, to_seq, events_ingested, proposal_id, rationale
         FROM dream_runs
         ORDER BY id DESC
         LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit_i], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, ran_at, from_seq, to_seq, events_ingested, proposal_id, rationale) = row?;
        out.push(DreamRun {
            id,
            ran_at,
            from_seq: to_u64(from_seq, "from_seq")?,
            to_seq: to_u64(to_seq, "to_seq")?,
            events_ingested,
            proposal_id,
            rationale,
        });
    }
    Ok(out)
}

/// Runs one dreaming pass against attenuated `AttentionLogReader` and `RankWeightProposer`
/// capabilities, offloading all blocking SQLite work off the current `LocalSet`.
///
/// # Errors
///
/// Returns [`Error::Ipc`], [`Error::Sqlite`], [`Error::Io`], or [`Error::Validation`] on failure.
pub async fn run_dream_cycle(
    db_path: &Path,
    reader: &dc::attention_log_reader::Client,
    proposer: &dc::rank_weight_proposer::Client,
    options: &DreamOptions,
) -> Result<DreamReport> {
    let open_path = db_path.to_path_buf();
    let (from_seq, last_prop_seq) = tokio::task::spawn_blocking(move || -> Result<(u64, u64)> {
        let conn = open_log(&open_path)?;
        Ok((attention_cursor(&conn)?, last_proposed_seq(&conn)?))
    })
    .await
    .map_err(|err| Error::Ipc(format!("dream db task failed: {err}")))??;

    let active_weights = fetch_active_weights(proposer).await?;
    let events = fetch_attention_events(reader, from_seq, options.batch_limit).await?;
    let to_seq = events.iter().map(|e| e.seq).max().unwrap_or(from_seq);
    let threads = fetch_thread_metadata(reader, &events).await?;
    let now_iso = format_epoch_secs(to_i64(options.now_epoch_secs, "now_epoch_secs")?)?;

    let work_path = db_path.to_path_buf();
    let mode = options.mode;
    let analysis_window = options.analysis_window;
    let salience_cfg = options.salience.clone();
    let events_for_db = events.clone();
    let threads_for_db = threads.clone();
    let now_for_db = now_iso.clone();
    let (events_ingested, signals_updated, proposed) = tokio::task::spawn_blocking(move || {
        let mut conn = open_log(&work_path)?;
        let (ingested, recent_events, recent_threads) = if mode == DreamMode::Apply {
            let inserted = store_attention_batch(&mut conn, &events_for_db, &threads_for_db, &now_for_db)?;
            let (ev, th) = load_recent_attention(&conn, analysis_window)?;
            (inserted, ev, th)
        } else {
            let (mut ev, mut th) = load_recent_attention(&conn, analysis_window)?;
            let seen: BTreeSet<u64> = ev.iter().map(|e| e.seq).collect();
            for item in &events_for_db {
                if !seen.contains(&item.seq) {
                    ev.push(item.clone());
                }
            }
            for t in &threads_for_db {
                th.insert(t.thread_id.clone(), t.clone());
            }
            (events_for_db.len(), ev, th)
        };
        let signals = compute_salience(&recent_events, &recent_threads, &now_for_db);
        if mode == DreamMode::Apply {
            replace_salience_signals(&mut conn, &signals)?;
        }
        let proposed =
            derive_weight_proposal(&active_weights, &recent_events, &recent_threads, &signals, &salience_cfg)?;
        Ok::<_, Error>((ingested, signals.len(), proposed))
    })
    .await
    .map_err(|err| Error::Ipc(format!("dream analysis task failed: {err}")))??;

    let mut proposal_id = None;
    let mut rationale = proposed.as_ref().map(|p| p.rationale.clone());

    if options.mode == DreamMode::Apply {
        if to_seq > from_seq {
            let mut ack = reader.ack_checkpoint_request();
            ack.get().set_consumer(&options.consumer);
            write_seq(ack.get().init_seq(), Seq::new(to_seq));
            ack.send().promise.await?;
        }
        if let Some(p) = &proposed
            && to_seq > last_prop_seq
        {
            let submitted_id = submit_weight_proposal(
                proposer,
                &options.proposer_id,
                &p.weights,
                &p.rationale,
                to_seq,
                options.now_epoch_secs,
            )
            .await?;
            proposal_id = Some(submitted_id);
            rationale = Some(p.rationale.clone());
        }

        let record_path = db_path.to_path_buf();
        let pid_clone = proposal_id.clone();
        let rat_clone = rationale.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let conn = open_log(&record_path)?;
            record_dream_run(
                &conn,
                &now_iso,
                from_seq,
                to_seq,
                events_ingested,
                pid_clone.as_deref(),
                rat_clone.as_deref(),
            )?;
            Ok(())
        })
        .await
        .map_err(|err| Error::Ipc(format!("dream record task failed: {err}")))??;
    }

    Ok(DreamReport {
        from_seq,
        to_seq,
        events_ingested,
        threads_updated: threads.len(),
        signals_updated,
        proposal_id,
        rationale,
        dry_run: options.mode == DreamMode::DryRun,
    })
}

/// Connects to a live `divining` Unix domain socket, acquires only `AttentionLogReader` and
/// `RankWeightProposer`, drops the root service capability, and runs one dreaming cycle.
///
/// # Errors
///
/// Returns [`Error::Ipc`], [`Error::Sqlite`], [`Error::Io`], or [`Error::Validation`] on failure.
pub async fn run_dream_over_uds(db_path: &Path, socket_path: &Path, options: &DreamOptions) -> Result<DreamReport> {
    let (service, task) = connect_uds::<dc::divining_service::Client>(socket_path).await?;
    let reader = service.attention_log_reader_request().send().promise.await?.get()?.get_reader()?;
    let proposer = service.rank_weight_proposer_request().send().promise.await?.get()?.get_proposer()?;
    drop(service);
    let result = run_dream_cycle(db_path, &reader, &proposer, options).await;
    drop(reader);
    drop(proposer);
    task.abort();
    drop(task.await);
    result
}

async fn fetch_active_weights(proposer: &dc::rank_weight_proposer::Client) -> Result<RankWeights> {
    let resp = proposer.active_weights_request().send().promise.await?;
    let w = resp.get()?.get_weights()?;
    Ok(RankWeights {
        urgency_blocking: w.get_urgency_blocking(),
        urgency_urgent: w.get_urgency_urgent(),
        unresolved_attachment: w.get_unresolved_attachment(),
        author_affinity: w.get_author_affinity(),
        board_affinity: w.get_board_affinity(),
        reply_velocity: w.get_reply_velocity(),
        unresolved_mention: w.get_unresolved_mention(),
        recency_weight: w.get_recency_weight(),
        recency_half_life_secs: w.get_recency_half_life_secs(),
        open_boost: w.get_open_boost(),
        skip_penalty: w.get_skip_penalty(),
        pin_boost: w.get_pin_boost(),
        dismiss_penalty: w.get_dismiss_penalty(),
        snooze_penalty: w.get_snooze_penalty(),
    })
}

async fn fetch_attention_events(
    reader: &dc::attention_log_reader::Client,
    from_seq: u64,
    batch_limit: u32,
) -> Result<Vec<AttentionEvent>> {
    let limit = batch_limit.max(1);
    let mut cursor = from_seq;
    let mut all = Vec::new();
    loop {
        let mut req = reader.read_since_request();
        write_cursor(req.get().init_cursor(), Cursor::new(cursor));
        req.get().set_limit(limit);
        let resp = req.send().promise.await?;
        let items = resp.get()?.get_events()?;
        let count = items.len();
        if count == 0 {
            break;
        }
        let mut page_max = cursor;
        for item in items {
            let seq = item.get_seq()?.get_value();
            let kind = capnp_engagement_kind(item.get_kind().map_err(|e| Error::Ipc(e.to_string()))?);
            let tid_raw = item.get_thread_id()?.to_str().map_err(|e| Error::Ipc(e.to_string()))?;
            let bid_raw = item.get_board_id()?.to_str().map_err(|e| Error::Ipc(e.to_string()))?;
            let meta = item.get_metadata_json()?.to_str().map_err(|e| Error::Ipc(e.to_string()))?;
            page_max = page_max.max(seq);
            all.push(AttentionEvent {
                seq,
                kind,
                thread_id: (!tid_raw.is_empty()).then(|| tid_raw.to_owned()),
                board_id: (!bid_raw.is_empty()).then(|| bid_raw.to_owned()),
                dwell_ms: item.get_dwell_ms(),
                metadata_json: meta.to_owned(),
                created_at: item.get_created_at(),
            });
        }
        if page_max <= cursor || count < limit {
            break;
        }
        cursor = page_max;
    }
    Ok(all)
}

async fn fetch_thread_metadata(
    reader: &dc::attention_log_reader::Client,
    events: &[AttentionEvent],
) -> Result<Vec<AttentionThread>> {
    let unique_ids: BTreeSet<String> = events.iter().filter_map(|e| e.thread_id.clone()).collect();
    let mut threads = Vec::new();
    for raw_id in unique_ids {
        let Ok(tid) = ThreadId::parse(&raw_id) else {
            continue;
        };
        let mut req = reader.get_thread_metadata_request();
        write_thread_id(req.get().init_thread_id(), &tid);
        let Ok(resp) = req.send().promise.await else {
            continue;
        };
        let summary = resp.get()?.get_summary()?;
        threads.push(AttentionThread {
            thread_id: summary.get_id()?.get_value()?.to_str().map_err(|e| Error::Ipc(e.to_string()))?.to_owned(),
            board_id: summary.get_board_id()?.get_value()?.to_str().map_err(|e| Error::Ipc(e.to_string()))?.to_owned(),
            author_id: summary.get_author_id()?.to_str().map_err(|e| Error::Ipc(e.to_string()))?.to_owned(),
            author_role: capnp_role_str(summary.get_author_role().map_err(|e| Error::Ipc(e.to_string()))?).to_owned(),
            title: summary.get_title()?.to_str().map_err(|e| Error::Ipc(e.to_string()))?.to_owned(),
            status: capnp_status_str(summary.get_status().map_err(|e| Error::Ipc(e.to_string()))?).to_owned(),
            urgency: capnp_urgency_str(summary.get_urgency().map_err(|e| Error::Ipc(e.to_string()))?).to_owned(),
            parent_ref: {
                let p = summary.get_parent_ref()?.to_str().map_err(|e| Error::Ipc(e.to_string()))?;
                (!p.is_empty()).then(|| p.to_owned())
            },
            reply_count: summary.get_reply_count(),
            unresolved_attachments: summary.get_unresolved_attachments(),
            last_activity_at: summary.get_last_activity_at(),
        });
    }
    Ok(threads)
}

async fn submit_weight_proposal(
    proposer: &dc::rank_weight_proposer::Client,
    proposer_id: &str,
    weights: &RankWeights,
    rationale: &str,
    based_on_seq: u64,
    created_at: u64,
) -> Result<String> {
    let mut req = proposer.propose_weights_request();
    let mut params = req.get();
    params.set_proposer_id(proposer_id);
    let mut wb = params.reborrow().init_weights();
    wb.set_urgency_blocking(weights.urgency_blocking);
    wb.set_urgency_urgent(weights.urgency_urgent);
    wb.set_unresolved_attachment(weights.unresolved_attachment);
    wb.set_author_affinity(weights.author_affinity);
    wb.set_board_affinity(weights.board_affinity);
    wb.set_reply_velocity(weights.reply_velocity);
    wb.set_unresolved_mention(weights.unresolved_mention);
    wb.set_recency_weight(weights.recency_weight);
    wb.set_recency_half_life_secs(weights.recency_half_life_secs);
    wb.set_open_boost(weights.open_boost);
    wb.set_skip_penalty(weights.skip_penalty);
    wb.set_pin_boost(weights.pin_boost);
    wb.set_dismiss_penalty(weights.dismiss_penalty);
    wb.set_snooze_penalty(weights.snooze_penalty);
    params.set_rationale(rationale);
    write_seq(params.reborrow().init_based_on_seq(), Seq::new(based_on_seq));
    params.set_created_at(created_at);
    let resp = req.send().promise.await?;
    Ok(resp.get()?.get_proposal()?.get_id()?.to_str().map_err(|e| Error::Ipc(e.to_string()))?.to_owned())
}

const fn capnp_engagement_kind(kind: dc::EngagementKind) -> EngagementKind {
    match kind {
        dc::EngagementKind::FeedImpression => EngagementKind::FeedImpression,
        dc::EngagementKind::ScrollSkip => EngagementKind::ScrollSkip,
        dc::EngagementKind::DwellSample => EngagementKind::DwellSample,
        dc::EngagementKind::ThreadOpened => EngagementKind::ThreadOpened,
        dc::EngagementKind::ReplySent => EngagementKind::ReplySent,
        dc::EngagementKind::ReactionSet => EngagementKind::ReactionSet,
        dc::EngagementKind::ThreadDismissed => EngagementKind::ThreadDismissed,
        dc::EngagementKind::ThreadSnoozed => EngagementKind::ThreadSnoozed,
    }
}

const fn capnp_role_str(role: dc::AuthorRole) -> &'static str {
    match role {
        dc::AuthorRole::Servitor => "servitor",
        dc::AuthorRole::Aeon => "aeon",
        dc::AuthorRole::Maintainer => "maintainer",
        dc::AuthorRole::Swarm => "swarm",
        dc::AuthorRole::Factory => "factory",
        dc::AuthorRole::Bridge => "bridge",
        dc::AuthorRole::System => "system",
    }
}

const fn capnp_status_str(status: dc::ThreadStatus) -> &'static str {
    match status {
        dc::ThreadStatus::Open => "open",
        dc::ThreadStatus::Resolved => "resolved",
        dc::ThreadStatus::Archived => "archived",
    }
}

const fn capnp_urgency_str(urgency: dc::Urgency) -> &'static str {
    match urgency {
        dc::Urgency::Normal => "normal",
        dc::Urgency::Blocking => "blocking",
        dc::Urgency::Urgent => "urgent",
    }
}

fn to_i64(value: u64, field: &str) -> Result<i64> {
    i64::try_from(value).map_err(|err| Error::Validation(format!("{field} overflows i64: {err}")))
}

fn to_u64(value: i64, field: &str) -> Result<u64> {
    u64::try_from(value).map_err(|err| Error::Validation(format!("negative {field}: {err}")))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        attention_cursor, list_salience_signals, load_recent_attention, recent_dream_runs, record_dream_run,
        replace_salience_signals, store_attention_batch,
    };
    use crate::log::open_log;
    use crate::salience::{AttentionEvent, AttentionThread, EngagementKind, compute_salience};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_db(label: &str) -> (PathBuf, PathBuf) {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("oi-dream-{label}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).expect("mkdir");
        let db = dir.join("memory.db");
        (dir, db)
    }

    #[test]
    fn stores_attention_batches_idempotently_and_persists_salience_and_runs() {
        // Setup
        let (dir, db) = temp_db("batch");
        let mut conn = open_log(&db).expect("open db");
        let threads = vec![AttentionThread {
            thread_id: "thr-1".to_owned(),
            board_id: "acme".to_owned(),
            author_id: "alice".to_owned(),
            author_role: "servitor".to_owned(),
            title: "Need review".to_owned(),
            status: "open".to_owned(),
            urgency: "urgent".to_owned(),
            parent_ref: None,
            reply_count: 1,
            unresolved_attachments: 1,
            last_activity_at: 1_000,
        }];
        let events = vec![
            AttentionEvent {
                seq: 1,
                kind: EngagementKind::ThreadOpened,
                thread_id: Some("thr-1".to_owned()),
                board_id: Some("acme".to_owned()),
                dwell_ms: 0,
                metadata_json: "{}".to_owned(),
                created_at: 1_010,
            },
            AttentionEvent {
                seq: 2,
                kind: EngagementKind::ReplySent,
                thread_id: Some("thr-1".to_owned()),
                board_id: Some("acme".to_owned()),
                dwell_ms: 0,
                metadata_json: "{}".to_owned(),
                created_at: 1_020,
            },
        ];

        // Execute
        let first = store_attention_batch(&mut conn, &events, &threads, "2026-12-19T00:00:00Z").expect("first store");
        let second = store_attention_batch(&mut conn, &events, &threads, "2026-12-19T00:00:01Z").expect("second store");
        let cursor = attention_cursor(&conn).expect("cursor");
        let (loaded_events, loaded_threads) = load_recent_attention(&conn, 10).expect("load");
        let signals = compute_salience(&loaded_events, &loaded_threads, "2026-12-19T00:00:00Z");
        replace_salience_signals(&mut conn, &signals).expect("replace signals");
        let board_signals = list_salience_signals(&conn, Some("board"), 10).expect("list signals");
        let run_id =
            record_dream_run(&conn, "2026-12-19T00:00:00Z", 0, 2, first, Some("wp-1"), Some("boost")).expect("run");
        let runs = recent_dream_runs(&conn, 5).expect("runs");

        // Assert
        assert_eq!(first, 2);
        assert_eq!(second, 0);
        assert_eq!(cursor, 2);
        assert_eq!(loaded_events.len(), 2);
        assert_eq!(loaded_threads.len(), 1);
        assert_eq!(board_signals.len(), 1);
        assert!((board_signals[0].score - 3.0).abs() < f64::EPSILON);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, run_id);
        assert_eq!(runs[0].proposal_id.as_deref(), Some("wp-1"));
        drop(fs::remove_dir_all(&dir));
    }
}
