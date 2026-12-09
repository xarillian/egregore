---
summary: How the daemon repairs a failing pull request without interrupting active runs.
tags: [egregore/workflows]
---
# CI repair

Egregore repairs failing factory PRs without interrupting active runs or fighting in-flight CI. For each open PR with a failed workflow on its current head, the daemon acts only when all of these hold:

1. The failed workflow is not `Review triage`.
2. No newer run of that workflow has started on the PR.
3. The failure is older than `ci_repair_delay_minutes` (default `10`).
4. No agent terminal is busy in the innermost checkout of the PR's head branch (a managed worktree, the main checkout, or another linked checkout).
5. Fewer than `max_ci_repair_attempts` (default `2`) repairs have run for that head.

When an idle or done agent terminal sits in that checkout, the daemon sends it a message with `hc send` naming the pull request, head SHA, failing workflow, and failed run URL, without launching a new agent. The message waits for a later pass while the agent's harness has no [[Harness slots|slot]] to give. When no live agent sits in that checkout, or only a plain shell or errored terminal sits there, the daemon launches a repair agent in the existing checkout of the head branch. It creates a new `pr-<number>` worktree only when the head branch is not checked out anywhere.

Both messages and launches count toward `max_ci_repair_attempts` for that head SHA in SQLite. A held message counts as no attempt. Once attempts run out, the daemon stops repairing that head.

## See also

- [[Harness slots]]
- [[Merge queue]]
- [[Daemon pass]]
- [[SQLite ledger]]
