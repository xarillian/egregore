---
summary: Records tool failures, stale docs, and workflow friction in the ledger and files snag issues.
tags: [egregore/commands]
---
# report

Usage: `egregore report`

Records tool failures, stale documentation, host quirks, and workflow friction in SQLite. See [Self-repair and self-improvement loops](#self-repair-and-self-improvement-loops). `report` files a new snag where the `[snags]` table of the reporting checkout points (`--project`, the current directory by default). A checkout without `.agents/egregore.toml` keeps its snags in the local ledger, so a private repository's friction never reaches a public tracker by default.

## See also

- [[Self-repair loops]]
- [[Shared skills]]
- [[SQLite ledger]]
