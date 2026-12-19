---
summary: Where oneironautics installs, which tools it needs, the environment it reads, and how it is tested.
tags: [egregore/oneironautics]
---
# Memory setup

## Install and link

The crate builds with the workspace, and `cargo install --path oneironautics` puts the binary on `PATH`. Each machine's `~/.agents` setup links `~/.agents/bin/memory` to it and registers the hooks in each harness's settings. That wiring is host-specific and stays outside this repository. See [[Workspace and distribution]].

## Tools it needs

| Tool | Needed for |
|---|---|
| `betterleaks` | Masking. Required: without it nothing is stored. See [[Secret masking]] |
| `git` | Resolving a directory to its project |

## Paths and environment

| Setting | Meaning | Default |
|---|---|---|
| `--db`, `ONEIRONAUTICS_DB` | The database file | `~/.agents/insights/memory.db` |
| `CLAUDE_CODE_SESSION_ID`, `PI_SESSION_ID`, `PI_SESSION_FILE` | Set by the harness to identify the active session | None |

## Dependencies

`oneironautics` depends on `capnp`, `capnp-rpc`, `clap`, `egregore-betterleaks`, `egregore-contracts`, `egregore-fulltext`, `egregore-harness-adapters`, `egregore-harness-core`, `egregore-ipc`, `rusqlite` (with the `functions` feature for `websearch()`), `serde`, `serde_json`, and `tokio`, and follows the workspace lints including `unused_crate_dependencies`.

## Tests

- `oneironautics/tests/memory_flow.rs` tests legacy `facts` to `notes` migration, concurrent first opens of an older database, `query` authorizer and missing-column error hints, `websearch()` FTS5 matching, non-binding note preamble wording, CLI rejection of retired `search` and `--everywhere` flags, comma- and space-separated `--from` IDs, and end-to-end ingest, superseding, pin expiry, and candidates.
- `apps/integration/tests/oneironautics_dreaming.rs` tests the end-to-end dreaming loop over Cap'n Proto RPC against a live `divining` server.

## See also

- [[oneironautics]]
- [[Dreaming and salience]]
- [[memory CLI]]
- [[Capabilities and IPC]]
