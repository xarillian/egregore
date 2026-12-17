---
summary: Every memory subcommand with its flags, and the rules of the guarded query command.
tags: [egregore/oneironautics]
---
# memory CLI

`~/.agents/bin/memory` is a link to the `oneironautics` binary. All commands take `--db <path>` to use another database. Errors print as `memory: <reason>` with a non-zero exit.

## Recall

| Command | Does |
|---|---|
| `search "<words>" [--meaning\|--fts] [--everywhere] [--limit n]` | Ranks facts and events. See [[Search and recall]] |
| `read <event id> [--around n]` | Prints the event in full (up to 20,000 characters) with `n` neighbours on each side, shortened to 400 |
| `read <fact id> --fact` | Prints a fact, its date, its sources, and what it supersedes or replaced |
| `list [--everywhere] [--since <date>] [--limit n]` | Lists recent sessions with harness, project, event count, title, and the opening prompt |
| `candidates [--everywhere] [--min n] [--limit n]` | Lists events read often and cited by no fact |
| `describe` | Prints the schema of the tables and views and counts of events by kind, sessions by project, and facts by project |

## Facts

| Command | Does |
|---|---|
| `record "<fact>" --from <ids> [...]` | Stores a fact. See [[Facts and pins]] |
| `pin <id> [--expires days]`, `forget <id>`, `pinned` | Manages pins |

## Hooks and maintenance

| Command | Does |
|---|---|
| `ingest --harness <h>`, `context --harness <h>` | Hook entry points. See [[Session ingestion]] |
| `migrate-redis` | Imports old `memory:pinned:*` pins from a local Redis into `pins`, through `redis-cli` |

## query

`memory query "<sql>"` runs one SQL statement and prints rows as JSON. An authorizer checks every action in the statement before SQLite runs it.

| Allowed | Denied |
|---|---|
| Reads, functions, and recursive queries | Every other statement |
| The pragmas `table_info`, `table_xinfo`, `foreign_key_list`, `index_list`, and `data_version` | Every other pragma |
| Inserts into `facts` and `fact_sources` | Inserts into any other table |
| Updates of `facts.superseded_by` | Updates and deletes of anything else |

A statement that writes is masked first. The rules let an agent write a fact, but they cannot edit or delete history. See [[Secret masking]].

### Token usage

The views `usage_by_role` and `session_context` report token usage, and `session_roles` gives each session its role. See [[Memory data model]]. A project's usage by role, harness, and model:

```sh
memory query "SELECT * FROM usage_by_role WHERE project = '/home/me/dev/projects/egregore' ORDER BY cache_read_tokens DESC"
```

The context of each session's first request and its largest context:

```sh
memory query "SELECT session_id, role, harness, requests, first_context, max_context FROM session_context WHERE project = '/home/me/dev/projects/egregore' ORDER BY max_context DESC"
```

## See also

- [[oneironautics]]
- [[Memory setup]]
- [[Memory data model]]
