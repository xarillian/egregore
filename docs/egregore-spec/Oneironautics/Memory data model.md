---
summary: Every table in memory.db, what it holds, and how the tables relate.
tags: [egregore/oneironautics]
---
# Memory data model

The database is one SQLite file in WAL mode with foreign keys on. `open_log` creates every table if it is missing and adds late columns (`sessions.title`, `sessions.role`, `facts.superseded_by`) to older files, so no separate migration step exists.

## Sessions and events

| Table | Holds |
|---|---|
| `sessions` | One row per session: id, harness (`claude`, `pi`, or `antigravity`), project, working directory, title, role, parent session id for a subagent, start and end times |
| `events` | One row per transcript event: session, `seq` (unique within the session), time, `kind`, `tool`, `call_id`, and masked `content` |
| `events_fts` | FTS5 index over event content, with the `porter unicode61` tokenizer, kept current by an insert trigger |
| `requests` | One row per model request: session, `request_key` (unique within the session), time, model, and the counts `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, and `output_tokens` |
| `watermarks` | The byte offset ingested so far in each transcript file |

Event kinds are `user`, `assistant`, `thinking`, `tool_call`, `tool_result`, `skill`, and `harness`. See [[Harness transcripts]].

## Token usage

`requests.input_tokens` is always the uncached part of the prompt. The `id` order of a session's requests is transcript order. `sessions.role` names the work the session was launched for, such as `implement` or `demiurge`. Only ingestion fills `requests` and `role`. See [[Session ingestion]] and the Role section of [[Harness transcripts]].

Three views report usage. `session_roles` gives each session its effective role: a subagent session takes its parent's role, and a session with no role is `other`. The two report views read their roles from it.

| View | Columns |
|---|---|
| `session_roles` | `session_id`, `project`, `harness`, and the effective `role` |
| `usage_by_role` | `project`, `role`, `harness`, `model`, and per group the `requests` count and the sums of `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, and `output_tokens` |
| `session_context` | `session_id`, `project`, `role`, `harness`, `requests`, `first_context`, and `max_context` |

A request's **context** is the sum of its uncached input, cache reads, and cache writes. `first_context` is the context of the session's first request, and `max_context` is its largest.

`open_log` creates the views with `CREATE VIEW IF NOT EXISTS`, so it does not change a view that already exists. A change to a view's SQL also needs a `DROP VIEW`.

## Facts

| Table | Holds |
|---|---|
| `facts` | One row per fact: project (or `everywhere`), text, write time, and `superseded_by` |
| `fact_sources` | The events each fact cites |
| `facts_fts` | FTS5 index over fact text, kept current by insert, update, and delete triggers |
| `pins` | Pinned facts with a pin time and an optional expiry |
| `accesses` | Which sessions looked up which fact, and when. This drives hot facts |
| `event_reads` | Which sessions read which event, and when |
| `fact_changes` | A log of fact updates and deletes, fed by triggers |

## Vectors

| Table | Holds |
|---|---|
| `event_vectors` | One vector per event chunk, per embedding model |
| `fact_vectors` | One vector per fact, per embedding model |

## Rules the schema enforces

- `events` and `requests` are append-only in practice: ingestion only inserts.
- `facts` is append-only by convention. `memory query` may insert facts and set `superseded_by`, and nothing else, so a fact is replaced by a newer one and never edited. See [[memory CLI]].
- Deleting a fact cascades to its sources, accesses, pin, and vector.

## See also

- [[oneironautics]]
- [[Session ingestion]]
- [[Facts and pins]]
- [[Search and recall]]
