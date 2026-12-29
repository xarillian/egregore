---
summary: Records tool failures, stale docs, and workflow friction in the ledger and files snag issues.
tags: [egregore/commands]
---
# report

Usage: `egregore snag`

Records tool failures, stale documentation, host quirks, and workflow friction in SQLite. See [[Self-repair loops]]. `snag` files a new snag where the `[snags]` table of the reporting checkout points (`--repo-path`, the current directory by default). A checkout without `.agents/egregore.toml` keeps its snags in the local ledger, so a private repository's friction never reaches a public tracker by default. A filed snag issue waits unqueued until someone writes its acceptance criteria and queues it for triage, as [[Self-repair loops]] describes.

The issue's body comes from the project's `snag` [[Templates|template]]. When the template has a placeholder that egregore does not fill in, the snag is still filed with the placeholder as written, and `snag` prints a warning that names the placeholder and the file. When the template cannot be read, the snag stays in the ledger and the note names the file.

## See also

- [[Self-repair loops]]
- [[Shared skills]]
- [[SQLite ledger]]
- [[Templates]]
