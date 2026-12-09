---
name: implementation-flow
description: Use this when starting an implementation to discover workflow order.
---

# Implementation Flow

This skill defines the default workflow order for GitHub-tracked tasks. Diverge when the task requires it.

If the GitHub issue has open questions, ambiguity, or unexpected complexity, stop and consult the maintainer instead of guessing.

If you are not already in a task worktree, open one under `.agents/worktrees` off the remote default branch (`master` or `main`). When started inside an existing task worktree and branch (such as by `egregore run`), stay in that worktree and on that branch, and open one pull request for the issue rather than splitting and stacking.

Review triage size limits, `max_diff_lines` and the decision model's context, are hold reasons for the maintainer, not targets. Never split, trim, compress, or restack a change to fit them, and never propose doing so. A size hold means the maintainer reviews the change as it is, so leave the pull request alone.

When the work calls for a follow-up issue, write it by `issue-authoring`.

The daemon keeps the issue In progress while you work on it. Do not change its labels or status.

Begin with `branch-standards` (unless a branch already exists), follow `commit-standards` for commits, verify everything locally, and finish with `pr-authoring`.

The maintainer reviews the pull request on GitHub. When review comments are addressed, reply on the pull request thread with what changed and the commit SHA.

Never merge a change yourself.
