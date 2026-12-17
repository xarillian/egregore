---
summary: "The standalone memory binary: what it stores, how it works, and a map of its notes."
tags: [egregore/oneironautics]
---
# oneironautics

`oneironautics` gives coding agents a memory across sessions. It logs every session's transcript into one SQLite database, finds past context by keyword or by meaning, and keeps short **facts** that agents record, pin, and supersede. Agents reach it through the `memory` command.

It is a separate binary in the monorepo. It shares no code with the `egregore` crates, and Egregore never calls it. The two meet only in the checkout and the workspace lints. See [[Workspace and distribution]].

## What it does

1. **Logs sessions.** Hooks pass each session's transcript to `oneironautics` as it grows. See [[Session ingestion]].
2. **Masks secrets first.** Nothing reaches the database unmasked, and nothing is stored if masking cannot run. See [[Secret masking]].
3. **Recalls.** `memory search` ranks past facts and events. See [[Search and recall]] and [[Embeddings]].
4. **Keeps facts.** A fact cites the events it came from, and a newer fact supersedes an older one. See [[Facts and pins]].
5. **Reports token usage.** Ingestion stores the token counts of each model request and the role of each session. `memory query` reads them by role, harness, and model, and per session. See [[Memory data model]].
6. **Briefs new sessions.** A starting session receives the usage instructions, pinned facts, and the facts that other sessions looked up most. See [[Facts and pins]].

## Notes

| Note | Covers |
|---|---|
| [[Memory data model]] | Every table and how they relate |
| [[Session ingestion]] | Hooks, watermarks, concurrency, and failure behaviour |
| [[Harness transcripts]] | How Claude Code, pi, and Antigravity transcripts become events |
| [[Secret masking]] | The fail-closed scan with `betterleaks` |
| [[Search and recall]] | Keyword search, hybrid ranking, and project scope |
| [[Embeddings]] | `chorus-embed`, chunking, and the embedding model |
| [[Facts and pins]] | Recording, superseding, pinning, and hot facts |
| [[memory CLI]] | Every subcommand and the guarded `query` |
| [[Memory setup]] | Install, paths, environment variables, and tests |

## Scope

Every session and fact belongs to a **project**, the canonical directory of the git repository the session ran in. A worktree shares its parent repository's project, so an agent in an Egregore worktree sees what the maintainer's session in the main checkout recorded. A fact may also be stored under `everywhere`, which every project sees. A directory outside git is its own project.

## See also

- [[Workspace and distribution]]
- [[Shared skills]]
- [[Glossary]]
