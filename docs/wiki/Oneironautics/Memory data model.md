---
summary: Every table and view in memory.db, what it holds, and how the tables relate.
tags: [egregore/oneironautics]
---
# Memory data model

`memory.db` is one SQLite file in WAL mode with foreign keys on. `open_log` upgrades older databases (including legacy `facts` schemas) inside one `IMMEDIATE` transaction so concurrent first opens never race on missing tables.

## Schema migrations and sessions

| Table | Holds |
|---|---|
| `schema_migrations` | Per-component schema version history (`component`, `version`, `applied_at`) |
| `sessions` | One row per session: `id`, `harness` (`claude`, `pi`, or `antigravity`), `project`, `cwd`, `title`, `role`, `parent_session_id`, `started_at`, and `ended_at` |
| `events` | One row per transcript event: `session_id`, `seq` (unique within session), `at`, `kind`, `tool`, `call_id`, and masked `content` |
| `events_fts` | FTS5 index over `events.content`, tokenized with `porter unicode61`, updated by insert trigger |
| `requests` | One row per model request: `session_id`, `request_key` (unique within session), `at`, `model`, `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, and `output_tokens` |
| `watermarks` | Byte offsets ingested per transcript file, plus `divining:attention` for dreaming |

Event kinds are `user`, `assistant`, `thinking`, `tool_call`, `tool_result`, `skill`, and `harness`. See [[Harness transcripts]].

## Token usage views

`requests.input_tokens` is always the uncached part of the prompt. Three views report usage:

| View | Columns |
|---|---|
| `session_roles` | `session_id`, `project`, `harness`, and effective `role` (subagents inherit their parent's role; unset defaults to `other`) |
| `usage_by_role` | `project`, `role`, `harness`, `model`, `requests`, and sums of `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, and `output_tokens` |
| `session_context` | `session_id`, `project`, `role`, `harness`, `requests`, `first_context`, and `max_context` |

## Notes and pins

| Table | Holds |
|---|---|
| `notes` | Dated non-binding notes: `id`, `project` (or `everywhere`), `note`, `written_at`, and `superseded_by` |
| `note_sources` | Cited event IDs for each note (`note_id`, `event_id`) |
| `notes_fts` | FTS5 index over `notes.note`, tokenized with `porter unicode61`, updated by insert, update, and delete triggers |
| `pins` | Pinned notes with `pinned_at` and optional `expires_at` |
| `accesses` | Which sessions looked up which note and when, driving hot notes |
| `event_reads` | Which sessions read which event and when |

## Attention and dreaming

| Table | Holds |
|---|---|
| `attention_events` | Sequenced engagement events pulled from `divining` (`seq`, `kind`, `thread_id`, `board_id`, `dwell_ms`, `metadata_json`, `created_at`, `at`) |
| `attention_threads` | Cached metadata for threads referenced by `attention_events` |
| `salience_signals` | Aggregated counts and scores per `(dimension, target)` across `board`, `author`, `author_role`, `urgency`, and `thread` |
| `dream_runs` | Completed dreaming cycles (`ran_at`, `from_seq`, `to_seq`, `events_ingested`, `proposal_id`, `rationale`) |

## Schema rules

- `events` and `requests` are append-only in practice: ingestion only inserts.
- `notes` is append-only by convention. `memory query` may insert into `notes` and `note_sources` and update `notes.superseded_by`, and nothing else. See [[memory CLI]].
- Deleting a note cascades to `note_sources`, `accesses`, and `pins`.

## See also

- [[oneironautics]]
- [[Session ingestion]]
- [[Notes and pins]]
- [[Dreaming and salience]]
- [[Search and recall]]
