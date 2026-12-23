---
summary: Every memory subcommand, and examples of token usage queries.
tags: [egregore/oneironautics]
---
# memory CLI

`~/.agents/bin/memory` links to the `oneironautics` binary. Every command accepts `--db <path>` to target another database file. Errors print as `memory: <reason>` with a non-zero exit code. `memory --version` prints the commit the binary was built from.

| Command | Does |
|---|---|
| `query "<sql>"` | Runs one read-only SQL statement and prints rows as JSON. See [[Searching the log]] |
| `dream start` | Opens a dream and lists the sessions that no dream has covered. See [[Dreams and notes]] |
| `dream note "<text>" --from <ids...>` | Saves a note in the open dream, citing comma-separated or space-separated event IDs |
| `dream end` | Closes the dream and records the sessions that it covered |
| `ingest <claude\|antigravity\|pi>` | Hook entry point that logs new transcript lines. See [[Session ingestion]] |
| `context <claude\|antigravity\|pi>` | Hook entry point that prints the memory instructions for a starting session |

## Token usage examples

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
- [[Searching the log]]
