## Session Memory

A local SQLite log stores past agent sessions and notes on this machine. Current project: `{{project}}`.

Use `~/.agents/bin/memory` to query past context and save notes. Newer notes take precedence when entries conflict; supersede an outdated note with `note --supersedes <id>`.

### Query first
- `query "<sql>"`: Run a single SQL statement. Writes are restricted to `notes`, `note_sources`, and `notes.superseded_by`.
  - Tables: `sessions(id, harness, project, cwd, title, role, parent_session_id, started_at, ended_at)`, `events(id, session_id, seq, at, kind, tool, call_id, content)`, `requests(id, session_id, request_key, at, model, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens)`, `notes(id, project, note, written_at, superseded_by)`, `note_sources(note_id, event_id)`, `pins(note_id, pinned_at, expires_at)`, `attention_events(seq, kind, thread_id, board_id, dwell_ms, metadata_json, created_at, at)`, `attention_threads(thread_id, board_id, author_id, author_role, title, status, urgency, parent_ref, reply_count, unresolved_attachments, last_activity_at, fetched_at)`, `salience_signals(dimension, target, opens, replies, reactions, skips, dismissals, snoozes, dwell_ms, impressions, score, updated_at)`, `dream_runs(id, ran_at, from_seq, to_seq, events_ingested, proposal_id, rationale)`.
  - FTS5 indexes: `events_fts(content)` (rowid = `events.id`), `notes_fts(note)` (rowid = `notes.id`).
  - `websearch('<words>')` turns web-search syntax (`"phrase"`, `or`, `-word`, `word*`) into a `MATCH` expression, so punctuation such as `issue-352` never breaks the query.
  - Example: `memory query "SELECT e.id, e.at, substr(e.content, 1, 140) FROM events_fts JOIN events e ON e.id = events_fts.rowid WHERE events_fts MATCH websearch('query terms') ORDER BY e.id DESC LIMIT 10"`
  - Example: `memory query "SELECT id, substr(written_at, 1, 10) AS date, note FROM notes WHERE superseded_by IS NULL ORDER BY id DESC LIMIT 10"`

### Read and browse
- `read <event id> [--around n]`: Read an event and its neighbors. Prefer a small window over a full session.
- `read <note id> --note`: Read a specific note with its date and cited events.
- `list [--since <iso>] [--limit <n>]`: List recent sessions in this project.
- `candidates`: Surface frequently read events not yet cited by an active note.
- `dream [--dry-run]`: Pull board attention events over RPC, refresh salience signals, and propose rank weight updates.
- `describe`: Show full SQLite schema and summary stats.

### Notes and pins
- `note "<text>" --from <event ids...> [--everywhere] [--supersedes <note id>] [--pin] [--expires <days>]`: Save an append-only note linked to source events (comma- or space-separated IDs).
- `pin <note id> [--expires <days>]`, `forget <note id>`, `pinned`: Manage notes shown at session start.
