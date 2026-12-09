---
summary: Label and ruleset reconciliation, repository health checks, the digest, and tuning metrics.
tags: [egregore/commands]
---
# sync, diagnose, brief, tally

Commands: `egregore sync`, `egregore diagnose`, `egregore brief`, and `egregore tally`

`sync` reconciles labels, the GitHub caller stub, and the [[Merge rule|merge rule]]. `diagnose` checks the manifest, reports the review size limit (`off` when `max_diff_lines = 0`), checks the guardrails and whether they cover the protected list, classifiers, lints, manifest, and CI entry point, the classifiers and lints themselves, the triage secrets in the repository's triage environment and the merge rule (with `--repo`), where the GitHub token comes from (never the token itself), each local decision model's file and command, and, for each `[[strata]]` entry, whether its `serve` program is on `PATH`, what its server serves now, and the host's available RAM against the entry's floor. `brief` builds or sends the morning digest. `tally` prints tuning metrics from the ledger.

## See also

- [[Merge rule]]
- [[Morning digest]]
- [[SQLite ledger]]
- [[Decision-model lints]]
- [[Local decision models]]
- [[Local coding model]]
