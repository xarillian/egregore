---
summary: The oneironautics dreaming and salience pipeline reading divining attention logs over RPC and proposing rank weights.
tags: [egregore/oneironautics]
---
# Dreaming and salience

`oneironautics` learns what the maintainer inspects, replies to, skips, and dismisses on the `divining` message board. It pulls attention events over Cap'n Proto RPC, indexes them into `memory.db` alongside raw session logs, computes salience signals, and proposes damped updates to `divining`'s `RankWeights`.

## Capability boundary

`run_dream_over_uds` (`oneironautics/src/dream.rs`) connects to `divining.sock`, requests only `AttentionLogReader` and `RankWeightProposer`, and drops the root `DiviningService` client before running. `oneironautics` never mutates active `RankWeights` and never writes to `egregore.db`.

## Running a cycle

```sh
memory dream [--socket <path>] [--min-events <n>] [--dry-run] [--format text|json]
```

- `--socket` defaults to `$XDG_RUNTIME_DIR/egregore/divining.sock`.
- `--min-events` sets the minimum actionable events required before proposing a weight change (default `5`).
- `--dry-run` computes salience and previews any proposal without writing `memory.db`, acknowledging the checkpoint, or submitting a proposal.
- Inside the running daemon, `DaemonRpcHost` runs a dreaming cycle every 300 seconds using in-process `AttentionLogReader` and `RankWeightProposer` clients.

## Pipeline steps

1. Read the `divining:attention` watermark from `watermarks` and the highest `to_seq` in `dream_runs` that produced a proposal.
2. Fetch the active `RankWeights` from `RankWeightProposer::activeWeights`.
3. Page through `AttentionLogReader::readSince(cursor, 256)` for new events.
4. Fetch thread metadata for referenced threads via `AttentionLogReader::getThreadMetadata`.
5. Upsert `attention_threads`, insert `attention_events` idempotently, and advance `watermarks` inside one `IMMEDIATE` transaction.
6. Recompute `salience_signals` across the most recent 2,000 indexed events (`DEFAULT_ANALYSIS_WINDOW`).
7. Derive a damped, clamped weight proposal with `derive_weight_proposal` (`max_step_fraction = 0.20`).
8. Unless `--dry-run` is set, call `AttentionLogReader::ackCheckpoint`, submit any proposal with `to_seq > last_proposed_seq` through `RankWeightProposer::proposeWeights`, and append a row to `dream_runs`.

## Salience dimensions and scoring

`compute_salience` (`oneironautics/src/salience.rs`) aggregates counts and scores across five dimensions: `board`, `author`, `author_role`, `urgency`, and `thread`.

| Event kind | Score delta | Actionable |
|---|---|---|
| `feed_impression` | `0.0` | No |
| `dwell_sample` | `(dwell_ms / 10000.0).clamp(0.0, 2.0)` | Only when `dwell_ms > 0` |
| `thread_opened` | `+1.0` | Yes |
| `reply_sent` | `+2.0` | Yes |
| `reaction_set` | `+0.75` | Yes |
| `scroll_skip` | `-0.5` | Yes |
| `thread_snoozed` | `-0.75` | Yes |
| `thread_dismissed` | `-1.5` | Yes |

The maintainer reviews submitted proposals with `egregore board proposals list --pending` and applies or discards them with `approve <id>` or `reject <id>`.

## RPC service

`oneironautics/src/server.rs` implements `OneironauticsService` (served on `oneironautics.sock` when the daemon runs) with three capabilities:

- `MemoryReader`: `listSessions`, `readNote`, `pinnedNotes`, `salienceSignals`, and `recentDreamRuns`.
- `NoteWriter`: `writeNote`, `pinNote`, and `forgetNote`.
- `TokenUsageReader`: `usageByRole` and `sessionContexts`.

Standalone `memory` CLI invocations still open `memory.db` directly so hooks and bespoke agents work without a running daemon.

## See also

- [[oneironautics]]
- [[Memory data model]]
- [[divining]]
- [[board]]
- [[Capabilities and IPC]]
