---
summary: The standalone memory binary that logs agent sessions to SQLite, recalls them by keyword or meaning, and keeps pinned facts.
tags: [egregore/architecture]
---
# oneironautics

`oneironautics` is a separate binary in this repository that gives agents a memory across sessions. It shares no code with the `egregore` crates, and Egregore does not call it. The `egregore` daemon and agents use it only as a tool, through the `memory` command.

## What it does

- **Logs sessions.** Hooks feed each session's transcript into SQLite as it grows, from Claude Code, pi, and Antigravity. Ingestion is incremental, so it reads only the lines it has not seen.
- **Masks secrets.** Text is redacted before it reaches the database. If masking fails, nothing is written.
- **Recalls by keyword or meaning.** `search` ranks matches by keyword (FTS5) and by embedding similarity. `--meaning` uses embeddings alone and `--fts` takes raw FTS5 syntax.
- **Keeps facts.** A fact is a durable statement that cites the events it came from. Facts are append-only: a newer fact supersedes an older one instead of replacing it.
- **Injects context at session start.** Pinned facts, and facts that sessions read often, are printed into each new session. Each scope, `everywhere` and the current project, gets a limited number.

## Scope

A session belongs to the project directory it ran in. A worktree shares its parent repository's memory, so an agent in an Egregore worktree sees what the maintainer's session in the main checkout recorded.

## Using it

The command is `~/.agents/bin/memory`, a link to the installed `oneironautics` binary.

| Goal | Command |
|---|---|
| Find past context | `memory search "<words>"` (`--meaning`, `--fts`, `--everywhere`) |
| Read an event and its neighbours | `memory read <event id> --around <n>` |
| Read a fact | `memory read <fact id> --fact` |
| List recent sessions | `memory list` |
| Find frequently read events not yet distilled into facts | `memory candidates` |
| Save a fact | `memory record "<fact>" --from <event ids> [--everywhere] [--supersedes <fact id>] [--pin]` |
| Pin, unpin, or list pinned facts | `memory pin <id>`, `memory forget <id>`, `memory pinned` |
| Inspect the schema, or run one guarded query | `memory describe`, `memory query "<sql>"` |

The hook entry points are `oneironautics ingest --harness <claude|pi|antigravity>` and `oneironautics context --harness <...>`.

## Storage and setup

- **Database:** `~/.agents/insights/memory.db`, or the path in `ONEIRONAUTICS_DB` or `--db`.
- **Embeddings:** `oneironautics/embed/build.sh` builds `chorus-embed` against `chorus-llm` and fetches the embedding model, so search can match by meaning. Without it, a default search prints a notice and returns keyword matches only, and `--meaning` fails.
- **Install:** the crate builds with the workspace. It has no dependency on the other crates.

## See also

- [[Workspace and distribution]]
- [[Shared skills]]
- [[Glossary]]
