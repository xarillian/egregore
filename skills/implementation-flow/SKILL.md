---
name: implementation-flow
description: Use this when starting an implementation to discover workflow order.
---

# Implementation flow

This skill defines the default workflow order for implementing tracked issues. Diverge from it when the task requires it.

## Before starting

- If the issue has open questions, ambiguity, or unexpected complexity, stop and consult the maintainer instead of guessing.
- If you are not already in a task worktree, create one under `.agents/worktrees` off the remote default branch.
- When started inside an existing task worktree and branch (such as by `egregore daemon run`), stay in that worktree and on that branch, and open one pull request (a merge request on GitLab) for the issue rather than splitting and stacking.
- The daemon keeps the issue in progress while you work on it. Do not change its labels or status.

## Workflow order

1. Create a task branch with `branch-standards` unless a branch already exists.
2. Implement the change and commit with `commit-standards`.
3. Run the project's verification command locally until all checks pass.
4. Open the pull request with `pr-authoring`.
5. Write any follow-up issue with `issue-authoring`.

## Review and holds

- Review triage holds (`Requires maintainer review: Classifier held diff`, `max_diff_lines`, and decision-model context limits) route the pull request to the maintainer. Never split, trim, compress, restack, or revert in-scope work to clear a classifier or size hold. Fix code only when a verdict names a fixed-rule failure. A failed `Lints` status is yours to fix.
- The maintainer reviews the pull request on the git forge. After addressing review comments, reply on the thread with what changed and the commit SHA.
- Never merge a change yourself.
