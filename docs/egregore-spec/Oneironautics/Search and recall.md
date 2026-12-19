---
summary: How memory query searches events and notes using SQLite FTS5, websearch(), and schema error hints.
tags: [egregore/oneironautics]
---
# Search and recall

`memory query "<sql>"` is the primary search and inspection interface over `memory.db`. It replaces the retired vector and hybrid search command.

## Full-text search with `websearch()`

`memory query` registers `websearch(text)` as a SQLite scalar function (backed by `egregore_fulltext::websearch` in `foundation/fulltext`). Raw `MATCH` strings still take SQLite FTS5 syntax, while `websearch()` quotes each term so punctuation such as `issue-352` or `egregore.db` never causes a syntax error:

- Plain words must all match.
- `"quoted words"` match as a phrase.
- `or` matches either side.
- A leading `-` excludes a word or phrase.
- A trailing `*` matches a prefix (`pill*` matches `pillar`).

A query with no included term matches nothing (`""`).

Example querying transcript events:

```sh
memory query "SELECT e.id, e.at, substr(e.content, 1, 140) FROM events_fts JOIN events e ON e.id = events_fts.rowid WHERE events_fts MATCH websearch('issue-352') ORDER BY e.id DESC LIMIT 10"
```

Example querying active notes:

```sh
memory query "SELECT id, substr(written_at, 1, 10) AS date, note FROM notes WHERE superseded_by IS NULL ORDER BY id DESC LIMIT 10"
```

## Schema error hints

When a query fails with `no such table` or `no such column`, `memory query` appends the column list of every core table in `memory.db` (`sessions`, `events`, `events_fts`, `requests`, `notes`, `notes_fts`, `note_sources`, `pins`, `accesses`, `event_reads`, `attention_events`, `attention_threads`, `salience_signals`, `dream_runs`) and suggests running `memory describe` for full DDL.

## Reading what you found

Each row returns an event or note ID. `memory read <event id> [--around <n>]` prints the event (up to 20,000 characters) and its neighbors in the session (shortened to 400 characters). `memory read <note id> --note` prints a note with its write date, cited event IDs, and supersession links. See [[memory CLI]].

## See also

- [[Notes and pins]]
- [[Memory data model]]
- [[memory CLI]]
- [[divining]]
