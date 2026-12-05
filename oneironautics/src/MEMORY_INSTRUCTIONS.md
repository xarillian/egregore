## Session Memory

A local SQLite log records what past sessions on this machine observed and decided. Current project: `{{project}}`.

Use `~/.agents/bin/memory` to search past context, inspect sessions, and record durable facts.

### Search & Read
- `search "<words>"`: Return matching fact and event snippets (keyword + semantic).
  - `--meaning`: Semantic search only (use when your phrasing differs from the log).
  - `--fts`: Raw FTS5 query syntax.
- `read <event id> [--around n]`: Read a specific event and its neighbors. Prefer reading a small window rather than an entire session.
- `read <fact id> --fact`: Read a specific fact.

### Browse & Inspect
- `list`: Show recent sessions with titles and opening prompts.
- `candidates`: Surface frequently read events that have not yet been distilled into facts.
- `describe`: Display database schema and stats.
- `query "<sql>"`: Run a single SQL statement. Writes are restricted to inserting into `facts` / `fact_sources` or updating `facts.superseded_by`.

### Record & Pin Facts
- `record "<fact>" --from <event ids> [--everywhere] [--supersedes <fact id>] [--pin]`: Save a durable fact linked to its source events.
  - The `facts` table is append-only. Never edit or delete outdated facts; supersede them with `--supersedes <fact id>`.
- Frequently accessed facts are automatically injected at session start. Manage pinned facts manually with:
  - `pin <fact id>`: Always inject this fact regardless of access count.
  - `forget <fact id>`: Unpin a fact.
  - `pinned`: List currently active pinned facts.
