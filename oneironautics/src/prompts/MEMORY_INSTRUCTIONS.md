## Session Memory

A local SQLite log records what past sessions on this machine observed and decided. Current project: `{{project}}`.

Use `~/.agents/bin/memory` to search past context, inspect sessions, and record durable facts. Newer entries win when entries contradict each other. Supersede outdated facts with `record --supersedes <id>`.

### Search and read
- `search "<words>"` (`--limit` default 10): Return matching fact and event snippets (keyword and semantic).
  - `--meaning`: Semantic search only (when your phrasing differs from the log).
  - `--fts`: Raw FTS5 query syntax.
- `read <event id> [--around n]`: Read a specific event and its neighbors. Prefer a small window over a full session.
- `read <fact id> --fact`: Read a specific fact.

### Browse and inspect
- `list [--since <iso>] [--limit <n>]`: Show recent sessions with titles and opening prompts.
- `candidates`: Surface frequently read events not yet distilled into facts.
- `describe`: Display database schema and stats.
- `query "<sql>"`: Run a single SQL statement (for more rows or custom order). Writes are restricted to `facts`, `fact_sources`, and `facts.superseded_by`.

### Record and pin facts
- `record "<fact>" --from <event ids> [--supersedes <fact id>] [--pin] [--expires <days>]`: Save a durable fact linked to its source events. The `facts` table is append-only. Supersede outdated facts rather than editing them.
- Frequently accessed facts are injected at session start. Manage pins with `pin <fact id> [--expires <days>]`, `forget <fact id>`, and `pinned`.
