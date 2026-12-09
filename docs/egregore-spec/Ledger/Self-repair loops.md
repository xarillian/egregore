---
summary: How agents record snags, how a snag becomes an issue, and how /mend reviews them.
tags: [egregore/ledger]
---
# Self-repair loops

Coding agents record snags with `egregore report`. Each snag carries a `fingerprint`, `kind` (`repair` or `improvement`), `repo`, `model`, `summary`, and optional `hypothesis`. The fingerprint is a hash of the kind, the repository, and the whitespace-normalized summary, so repeat reports increment one record.

The first report of a fingerprint files an issue on the project's snag target, unless the target is `ledger` or the report passes `--no-issue`. A `repair` snag becomes a `[self-repair]` `Bug` at `p1`, and an `improvement` snag becomes a `[self-improvement]` `Enhancement` at `p2`. Both carry a `snag:<kind>` label and go straight to triage. Because `egregore` manages itself as a project, issue triage judges the generated issue, and `Review triage` judges any self-modification PR before merge. The generated issue labels the summary as the reporting agent's observation and the hypothesis as its unverified inference.

The `/mend` command reviews the recorded snags in an interactive session and proposes fixes for the maintainer to approve.

## See also

- [[report]]
- [[Shared skills]]
- [[SQLite ledger]]
- [[Project manifest]]
