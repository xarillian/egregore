---
summary: "The standalone memory binary: what it stores, how it works, and a map of its notes."
tags: [egregore/oneironautics]
---
# oneironautics

`oneironautics` gives coding agents a memory across sessions. It logs every session's transcript into `~/.agents/insights/memory.db`, searches events and notes with `memory query` and `websearch()`, saves dated non-binding **notes**, and learns board attention salience from `divining` through Cap'n Proto RPC. Agents reach it through the `memory` command.

It runs standalone for agents outside the factory and depends only on `foundation/` crates (`egregore-betterleaks`, `egregore-contracts`, `egregore-fulltext`, `egregore-ipc`) and `harness/` crates (`egregore-harness-core`, `egregore-harness-adapters`). When the daemon runs, `DaemonRpcHost` also serves `OneironauticsService` on `oneironautics.sock`. See [[Workspace and distribution]] and [[Capabilities and IPC]].

## What it does

1. **Logs sessions.** Hooks pass each session's transcript to `oneironautics` as it grows. See [[Session ingestion]].
2. **Masks secrets first.** Nothing reaches the database unmasked, and nothing is stored if masking cannot run. See [[Secret masking]].
3. **Queries with FTS5.** `memory query` runs authorizer-guarded SQL with the `websearch()` scalar function over `events_fts` and `notes_fts`. See [[Search and recall]].
4. **Keeps dated notes.** A note cites the events it came from, and a newer note supersedes an older one. See [[Notes and pins]].
5. **Reports token usage.** Ingestion stores the token counts of each model request and the role of each session. See [[Memory data model]].
6. **Dreams over board attention.** `memory dream` pulls attention events from `divining` over `AttentionLogReader`, computes salience signals, and proposes damped rank weights through `RankWeightProposer`. See [[Dreaming and salience]].
7. **Briefs new sessions.** A starting session receives `MEMORY_INSTRUCTIONS.md`, `NOTES_PREAMBLE.md`, pinned notes, and hot notes. See [[Notes and pins]].

## Notes

| Note | Covers |
|---|---|
| [[Memory data model]] | Every table and view in `memory.db` and how they relate |
| [[Session ingestion]] | Hooks, watermarks, concurrency, and failure behavior |
| [[Harness transcripts]] | Shared `harness/adapters` parsers turning Claude Code, pi, and Antigravity transcripts into events |
| [[Secret masking]] | The fail-closed scan with `betterleaks` |
| [[Search and recall]] | `memory query`, `websearch()`, schema error hints, and reading event windows |
| [[Notes and pins]] | Saving, superseding, pinning, hot notes, and session briefings |
| [[Dreaming and salience]] | `memory dream`, salience dimensions, weight proposals, and `OneironauticsService` |
| [[memory CLI]] | Every `memory` subcommand and the guarded `query` rules |
| [[Memory setup]] | Install, paths, dependencies, environment variables, and tests |

## Scope

Every session and note belongs to a **project**, the canonical directory of the git repository the session ran in. A worktree shares its parent repository's project. A note may also be stored under `everywhere`, which every project sees. A directory outside git is its own project.

## See also

- [[Workspace and distribution]]
- [[Capabilities and IPC]]
- [[Shared skills]]
- [[Glossary]]
