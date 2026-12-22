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
| `CLAUDE_CODE_SESSION_ID`, `PI_SESSION_ID`, `PI_SESSION_FILE` | Set by the harness. `memory dream start` uses them to leave out the dreamer's own session | None |

## Dependencies

`oneironautics` depends on `capnp`, `clap`, `egregore-betterleaks`, `egregore-contracts`, `egregore-fulltext`, `egregore-harness-adapters`, `egregore-harness-core`, `egregore-ipc`, `rusqlite` (with the `functions` feature for `websearch()`), `serde`, `serde_json`, and `tokio`, and follows the workspace lints including `unused_crate_dependencies`.

## Tests

- `oneironautics/tests/memory_flow.rs` runs the binary the way hooks and agents do: ingest and both searches, recorded hook failures, the session-start instructions, query limits, a whole dream, and the upgrade of an older log, alone and with several processes at once.
- Unit tests beside `query.rs` and `dreams.rs` cover refused writes, the time limit, schema hints, and the rules of a dream.
- `apps/integration/tests/oneironautics_dreaming.rs` tests the end-to-end dreaming loop over Cap'n Proto RPC against a live `divining` server.

## See also

- [[oneironautics]]
- [[Dreaming and salience]]
- [[memory CLI]]
- [[Capabilities and IPC]]
