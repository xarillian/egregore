---
summary: Every memory subcommand with its flags, and the rules of the guarded query command.
tags: [egregore/oneironautics]
---
# memory CLI

`~/.agents/bin/memory` links to the `oneironautics` binary. Every command accepts `--db <path>` to target another database file. Errors print as `memory: <reason>` with a non-zero exit code.

## Recall and browsing

| Command | Does |
|---|---|
| `query "<sql>"` | Runs one authorizer-guarded SQL statement and prints rows as JSON. Supports `websearch('<words>')` for FTS5 queries. See [[Search and recall]] |
| `read <event id> [--around n]` | Prints the event (up to 20,000 characters) with `n` neighbors on each side (shortened to 400 characters) |
| `read <note id> --note` | Prints a note, its write date, its cited events, and its supersession links |
| `list [--since <date>] [--limit n]` | Lists recent sessions in the current project with harness, event count, title, and opening prompt |
| `candidates [--min n] [--limit n]` | Lists events read in at least `n` distinct sessions (default `2`) and cited by no active note |
| `describe` | Prints full DDL, FTS5 and `websearch()` notes, event counts, session counts, note counts, and attention and dreaming counts |

## Notes and pins

| Command | Does |
|---|---|
| `note "<text>" --from <ids...> [--everywhere] [--supersedes <id>] [--pin] [--expires <days>]` | Saves an append-only dated note citing comma-separated or space-separated event IDs. See [[Notes and pins]] |
| `pin <id> [--expires <days>]` | Pins an active note for session-start briefings |
| `forget <id>` | Removes a pin from a note |
| `pinned` | Lists pinned and hot notes for `everywhere` and the current project |

## Dreaming and hooks

| Command | Does |
|---|---|
| `dream [--socket <path>] [--min-events n] [--dry-run] [--format text\|json]` | Pulls `divining` attention logs over Cap'n Proto RPC, refreshes salience signals, and proposes rank weights. See [[Dreaming and salience]] |
| `ingest <claude\|antigravity\|pi>` | Hook entry point that ingests new transcript lines. See [[Session ingestion]] |
| `context <claude\|antigravity\|pi>` | Hook entry point that emits session-start memory context |

## `query` authorizer rules

`memory query "<sql>"` checks every SQLite action before running the statement:

| Allowed | Denied |
|---|---|
| Reads, functions (including `websearch`), and recursive queries | Every other statement |
| Pragmas `table_info`, `table_xinfo`, `foreign_key_list`, `index_list`, and `data_version` | Every other pragma |
| Inserts into `notes` and `note_sources` | Inserts into any other table |
| Updates of `notes.superseded_by` | Updates and deletes of anything else |
| FTS5 shadow updates triggered by permitted `notes` writes | Direct writes to `events`, `requests`, or dreaming tables |

Write statements are masked with `betterleaks` before execution. See [[Secret masking]].

### Token usage examples

```sh
memory query "SELECT * FROM usage_by_role WHERE project = '/home/me/dev/projects/egregore' ORDER BY cache_read_tokens DESC"
```

```sh
memory query "SELECT session_id, role, harness, requests, first_context, max_context FROM session_context WHERE project = '/home/me/dev/projects/egregore' ORDER BY max_context DESC"
```

## See also

- [[oneironautics]]
- [[Memory setup]]
- [[Memory data model]]
- [[Dreaming and salience]]
