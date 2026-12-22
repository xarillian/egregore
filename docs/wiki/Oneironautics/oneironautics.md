---
summary: "The standalone memory binary: what it stores, how it works, and a map of its notes."
tags: [egregore/oneironautics]
---
# oneironautics

`oneironautics` keeps a log of every coding agent session on the machine in `~/.agents/insights/memory.db` and lets agents search it with SQL. Agents reach it through the `memory` command. The log records what was said and done. It does not say what is true, because an agent may have been wrong and the code may have changed since.

It runs without the daemon and depends only on `foundation/` crates (`egregore-betterleaks`, `egregore-contracts`, `egregore-fulltext`, and `egregore-ipc`) and `harness/` crates (`egregore-harness-core` and `egregore-harness-adapters`). See [[Workspace and distribution]].

## What it does

1. **Logs sessions.** Hooks pass each session's transcript to `oneironautics` as it grows. Agents log nothing themselves. See [[Session ingestion]].
2. **Masks secrets first.** Nothing reaches the database unmasked, and nothing is stored if masking cannot run. See [[Secret masking]].
3. **Answers read-only SQL.** `memory query` searches by word and by exact string. See [[Searching the log]].
4. **Tells new sessions how to search.** A starting session receives `MEMORY_INSTRUCTIONS.md` and nothing else. See [[Searching the log]].
5. **Keeps notes from dreams.** Only a dream writes notes. See [[Dreams and notes]].
6. **Reports token usage.** Ingestion stores the token counts of each model request and the role of each session. See [[Memory data model]].
7. **Learns from board attention.** The daemon pulls attention events from `divining`, computes salience signals, and proposes damped rank weights. See [[Dreaming and salience]].

## Notes

| Note | Covers |
|---|---|
| [[Memory data model]] | Every table and view in `memory.db` and how they relate |
| [[Session ingestion]] | Hooks, watermarks, concurrency, and failure behavior |
| [[Harness transcripts]] | Shared `harness/adapters` parsers turning Claude Code, pi, and Antigravity transcripts into events |
| [[Secret masking]] | The fail-closed scan with `betterleaks` |
| [[Searching the log]] | `memory query`, both text indexes, `websearch()`, and the limits on a query |
| [[Dreams and notes]] | `memory dream` and the notes that it writes |
| [[Dreaming and salience]] | Board attention, salience dimensions, and weight proposals |
| [[memory CLI]] | Every `memory` subcommand |
| [[Memory setup]] | Install, paths, dependencies, environment variables, and tests |

## Scope

Every session belongs to a **project**, the canonical directory of the git repository the session ran in. A worktree shares its parent repository's project. A directory outside git is its own project. Queries see every project.

## See also

- [[Workspace and distribution]]
- [[Capabilities and IPC]]
- [[Shared skills]]
- [[Glossary]]
