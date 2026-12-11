---
name: branch-standards
description: Use when creating a new branch.
---

# Branch standards

Name task branches `egregore/<issue-id>-<short-slug>`, for example `egregore/42-extract-triage-engine` or `egregore/eng-42-extract-triage-engine` (or `feature/<issue-id>-<short-slug>`).

Keep the issue identifier in the branch name so review triage and worktree cleanup can resolve the linked issue on the configured tracker even when a pull request body lacks a closing keyword.
