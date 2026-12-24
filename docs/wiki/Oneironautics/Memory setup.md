---
summary: Where oneironautics installs, which tools it needs, the environment it reads, and how it is tested.
tags: [egregore/oneironautics]
---
# Memory setup

## Install and link

The crate builds with the workspace. From a checkout, `cargo install --locked --path oneironautics --root <root>` installs it, where `<root>` is the install root that holds `egregore`, such as `~/.local`.

Both binaries open `memory.db`, so they should come from the same commit. [[update]] updates it together with `egregore` when it is in the same `bin/`. `cargo xtask install` does so when cargo records it as installed in the root that receives `egregore`, so install it with `cargo install` rather than copying the binary there. Neither installs it where it is missing. `cargo xtask install` installs `egregore` first, so a failed `oneironautics` build there leaves the two on different commits until it is run again. `oneironautics --version` prints the commit it was built from.

Agents run `oneironautics query` by name, so the root's `bin/` has to be on the login `PATH`.

## Register the hooks

A session is logged only when its harness runs the two hooks that [[Session ingestion]] describes. Machine dotfiles hold that wiring, which stays outside this repository. See [[Workspace and distribution]].

- **Claude Code:** run `oneironautics context claude` on `SessionStart`, and `oneironautics ingest claude` on `Stop` and `SessionEnd`.
- **Antigravity:** run `oneironautics context antigravity` on `SessionStart`, and `oneironautics ingest antigravity` on `PostInvocation` and `Stop`.
- **pi:** add the package in `oneironautics/pi/` to `packages` in `~/.pi/agent/settings.json`. Pi has no shell hooks, so this extension runs both commands.

## Move an existing log

Before 2026-12, the log sat in `~/.agents/insights/`. `oneironautics` does not look there, and starts an empty log at the new path. To keep an older log, close every agent session, then move `memory.db`, `memory.db-wal`, and `memory.db-shm` together before a hook runs.

## Tools it needs

| Tool | Needed for |
|---|---|
| `betterleaks` | Masking. Required: without it nothing is stored. See [[Secret masking]] |
| `git` | Resolving a directory to its project |

## Paths and environment

| Setting | Meaning | Default |
|---|---|---|
| `--db`, `ONEIRONAUTICS_DB` | The database file | `$XDG_STATE_HOME/oneironautics/memory.db`, or `~/.local/state/oneironautics/memory.db` |
| `CLAUDE_CODE_SESSION_ID`, `PI_SESSION_ID`, `PI_SESSION_FILE` | Set by the harness. `oneironautics dream start` uses them to leave out the dreamer's own session | None |

## Dependencies

`oneironautics` depends on `clap`, `egregore-betterleaks`, `egregore-contracts`, `egregore-fulltext`, `egregore-harness-adapters`, `egregore-harness-core`, `rusqlite` (with the `functions` feature for `websearch()`), and `serde_json`, and follows the workspace lints including `unused_crate_dependencies`.

## Tests

- `oneironautics/tests/memory_flow.rs` runs the binary the way hooks and agents do: ingest and both searches, recorded hook failures, the session-start instructions, query limits, a whole dream, and the upgrade of an older log, alone and with several processes at once.
- Unit tests beside `query.rs` and `dreams.rs` cover refused writes, the time limit, schema hints, and the rules of a dream.

## See also

- [[oneironautics]]
- [[memory CLI]]
- [[Capabilities and IPC]]
