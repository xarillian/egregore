---
summary: Records tool failures, stale docs, and workflow friction in the ledger and files snag issues.
tags: [egregore/commands]
---
# report

Usage: `egregore snag`

Records tool failures, stale documentation, host quirks, and workflow friction in SQLite. See [[Self-repair loops]]. `snag` files a new snag where the `[snags]` table of the reporting checkout points (`--repo-path`, the current directory by default). A checkout without `.agents/egregore.toml` keeps its snags in the local ledger, so a private repository's friction never reaches a public tracker by default. A filed snag issue waits unqueued until someone writes its acceptance criteria and queues it for triage, as [[Self-repair loops]] describes.

## See also

- [[Self-repair loops]]
- [[Shared skills]]
- [[SQLite ledger]]
