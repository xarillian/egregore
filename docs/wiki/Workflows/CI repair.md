---
summary: How the daemon repairs a failing pull request without interrupting active runs.
tags: [egregore/workflows]
---
# CI repair

Egregore repairs failing factory PRs without interrupting active runs or fighting in-flight CI. For each open PR with a failed workflow or a failed `Lints` status on its current head, the daemon acts only when all of these hold:

1. The failed workflow is not `Review triage`.
2. No newer run of that workflow has started on the PR.
3. The maintainer has not approved a head whose lints failed.
4. The failure is older than the manifest's `[ci] repair_delay_minutes` (default `10`).
5. The pull request carries a [[Fingerprints|fingerprint]], and no agent carrying it is busy or stopped on an error.
6. Fewer than the manifest's `[ci] max_repair_attempts` (default `2`) repairs have run for that head.

A failed `Lints` status is repaired before a failed workflow, and both count toward the same attempts. Only a `Lints failed:` status from a trusted creator starts a repair (see [[Decision-model lints#In CI]]). The agent gets the lint report on the head, or the status description and a pointer to `egregore lint` when no usable report exists. A report that cannot be read delays the repair a pass. On GitLab, a failed pipeline is left alone while the lints hold the change or could not judge it.

When an idle or done agent carries the fingerprint, the daemon sends it a message with `hc send` naming the pull request, head SHA, failing workflow, and failed run URL, without launching a new agent. The message waits for a later pass while the agent's harness has no [[Harness slots|slot]] to give. When no live agent carries it, the daemon launches a repair agent with that fingerprint in the checkout whose git directory carries it. When no checkout carries it, the daemon creates a `pr-<number>` worktree at the pull request's pushed head, tracking `origin/<head>`. A local branch behind that head fast-forwards, and a local branch that diverged from it refuses the launch and keeps its commits. An agent carrying the fingerprint that stopped on an error holds the work: the issue has the condition `agent_errored` until someone closes that agent.

On GitHub, the launch prompt includes the end of each failed job's log from the failed run under the job's name. The daemon strips timestamp prefixes and ANSI escape sequences, ends each log at its last `##[error]` line when one exists, and keeps fewer than 4,000 characters per job. When the daemon cannot fetch a log, it sends the prompt with only the run URL and logs a `read CI job logs` fault. Prompts on GitLab and Forgejo carry only the run URL, and `hc send` messages to a live agent carry only the run URL.

A pull request without a fingerprint, such as one opened by hand, gets no message, no agent, and no worktree.

Both messages and launches count toward `[ci] max_repair_attempts` for that head SHA in SQLite. A held message counts as no attempt. Once attempts run out, the daemon stops repairing that head.

While a repair waits, the [[Work state]] of the issue says why: `ci`, `ci_repair_delay`, `repair_attempts_used_up`, or what holds the hand-over.

## See also

- [[Harness slots]]
- [[Merge queue]]
- [[Daemon pass]]
- [[SQLite ledger]]
