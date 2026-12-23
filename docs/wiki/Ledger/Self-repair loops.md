---
summary: How agents record snags, how a snag becomes an issue, and how /mend reviews them.
tags: [egregore/ledger]
---
# Self-repair loops

Coding agents record snags with `egregore snag`. Each snag carries a `fingerprint`, `kind` (`repair` or `improvement`), `repo`, `model`, `summary`, and optional `hypothesis`. The fingerprint is a hash of the kind, the repository, and the whitespace-normalized summary, so repeat reports increment one record.

The first report of a fingerprint files an issue on the project's snag target, unless the target is `ledger` or the report passes `--no-issue`. A `repair` snag becomes a `[self-repair]` `Bug` at `p1`, and an `improvement` snag becomes a `[self-improvement]` `Enhancement` at `p2`. Both carry a `snag:<kind>` label. The generated issue labels the summary as the reporting agent's observation and the hypothesis as its unverified inference, and it has no acceptance criteria.

A new snag issue is not queued for triage. Where it starts depends on the tracker:

- **GitHub:** Backlog.
- **GitLab:** no stage label.
- **Forgejo:** under-specified. The ledger holds this stage, and no command changes it. To queue the issue, close it, wait for the daemon to release it, and reopen it.
- **Linear:** the `not_ready_state` from `[tracker]`, or the first backlog state that no stage uses if the team has no state of that name. If the team has neither, `egregore` files no issue. A team that `[snags]` names has no `not_ready_state` setting, so its snags go to the state named Backlog, or to another backlog state.

The issue waits there until someone writes its acceptance criteria and queues it. Issue triage judges it then. Because `egregore` manages itself as a project, `Review triage` judges any self-modification PR before merge.

The `/mend` command reviews the recorded snags in an interactive session and proposes fixes for the maintainer to approve.

## See also

- [[report]]
- [[Shared skills]]
- [[SQLite ledger]]
- [[Project manifest]]
