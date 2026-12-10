---
summary: Where oneironautics installs, which tools it needs, the environment it reads, and how it is tested.
tags: [egregore/oneironautics]
---
# Memory setup

## Install and link

The crate builds with the workspace, and `cargo install --path oneironautics` puts the binary on the `PATH`. Each machine's `~/.agents` setup links `~/.agents/bin/memory` to it and registers the hooks in each harness's settings. That wiring is host-specific and stays outside this repository. See [[Workspace and distribution]].

## Tools it needs

| Tool | Needed for |
|---|---|
| `betterleaks` | Masking. Required: without it nothing is stored. See [[Secret masking]] |
| `git` | Resolving a directory to its project |
| `chorus-embed` and the embedding model | Searching by meaning. Optional. See [[Embeddings]] |
| `redis-cli` | `migrate-redis` only |

## Paths and environment

| Setting | Meaning | Default |
|---|---|---|
| `--db`, `ONEIRONAUTICS_DB` | The database file | `~/.agents/insights/memory.db` |
| `ONEIRONAUTICS_EMBED_BIN` | The `chorus-embed` binary | See [[Embeddings]] |
| `EGREGORE_DIR` | The checkout that holds `oneironautics/embed` | `~/dev/projects/egregore` |
| `CLAUDE_CODE_SESSION_ID`, `PI_SESSION_ID`, `PI_SESSION_FILE` | Set by the harness. They tell the CLI which session it runs in | None |

## Dependencies

The crate depends on `clap`, `egregore-betterleaks` (the shared `betterleaks` invocation), `rusqlite`, `serde`, and `serde_json`, and follows the workspace lints. The `unused_crate_dependencies` rule of the `egregore` crates applies here as well.

## Tests

`oneironautics/tests/memory_flow.rs` runs five flows against a temporary database and fake masking and embedding programs:

- Ingesting Claude, pi, and Antigravity transcripts twice adds each event once.
- Masking replaces verbatim and decoded secrets, and fails closed when the scanner is missing.
- Search by keyword and by embedding, fact supersession, and event windows.
- Pin expiry, forgetting, exclusion of superseded facts, and the session briefing.
- The query authorizer allows reads and fact writes and blocks other mutations.

## See also

- [[oneironautics]]
- [[Embeddings]]
- [[memory CLI]]
