---
summary: Every table and view in memory.db, what it holds, and how the tables relate.
tags: [egregore/oneironautics]
---
# Memory data model

`memory.db` is one SQLite file in WAL mode with foreign keys on. `schema_migrations` records its version, now 4. The first writer to open an older log saves a copy beside it as `memory.db.before-v4` and then upgrades the log inside one `IMMEDIATE` transaction, so processes that open it together take turns. The upgrade to version 4 removed every existing note, the tables behind pins and reads, the copy of the board's attention log, and all `thinking` events.

## Schema migrations and sessions

| Table | Holds |
|---|---|
| `schema_migrations` | Per-component schema version history (`component`, `version`, `applied_at`) |
| `sessions` | One row per session: `id`, `harness` (`claude`, `pi`, or `antigravity`), `project`, `cwd`, `title`, `role`, `parent_session_id`, `started_at`, and `ended_at` |
| `events` | One row per transcript event: `session_id`, `seq` (unique within session), `at`, `kind`, `tool`, `call_id`, and masked `content` |
| `events_fts` | FTS5 index over `events.content`, tokenized with `porter unicode61`, updated by insert trigger |
| `events_exact` | FTS5 trigram index over `events.content` for `LIKE '%...%'`, updated by insert trigger |
| `requests` | One row per model request: `session_id`, `request_key` (unique within session), `at`, `model`, `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, and `output_tokens` |
| `watermarks` | Byte offsets ingested per transcript file |

Event kinds are `user`, `assistant`, `tool_call`, `tool_result`, `skill`, and `harness`. See [[Harness transcripts]].

## Token usage views

`requests.input_tokens` is always the uncached part of the prompt. Three views report usage:

| View | Columns |
|---|---|
| `session_roles` | `session_id`, `project`, `harness`, and effective `role` (subagents inherit their parent's role; unset defaults to `other`) |
| `usage_by_role` | `project`, `role`, `harness`, `model`, `requests`, and sums of `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, and `output_tokens` |
| `session_context` | `session_id`, `project`, `role`, `harness`, `requests`, `first_context`, and `max_context` |

## Dreams and notes

| Table | Holds |
|---|---|
| `dreams` | One row per dream: `id`, `session_id` of the dreamer when the harness names it, `started_at`, and `ended_at` |
| `dream_sessions` | The sessions each ended dream covered (`dream_id`, `session_id`) |
| `notes` | Notes from dreams: `id`, `dream_id`, `note`, and `written_at` |
| `note_sources` | Cited event IDs for each note (`note_id`, `event_id`) |

See [[Dreams and notes]].

## Schema rules

- `events` and `requests` are append-only in practice: ingestion only inserts.
- `oneironautics query` writes nothing. Notes come only from `oneironautics dream`.

## See also

- [[oneironautics]]
- [[Session ingestion]]
- [[Dreams and notes]]
- [[Searching the log]]
