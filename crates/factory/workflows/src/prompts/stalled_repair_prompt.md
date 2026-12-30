# Continue the Repair of PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`. The pull request's pushed head is `{{head_sha}}`. If `git log` does not show that commit, someone pushed after this worktree opened: run `git pull --ff-only` before you change anything.

{{earlier_agent}}

Read the state of the pull request on the git forge first: its CI, its conflicts with the default branch, its review triage and lints, and its unresolved threads. Fix what still stands, verify locally, and push commits to update PR #{{pr_number}}. Do not open a duplicate pull request.

- {{pull_request_markers}}
- Review triage holds (classifier holds and size limits `max_diff_lines` and decision-model context) are hold reasons for the maintainer, not targets. Never split, trim, compress, restack, or revert in-scope work to clear them. Fix code only when a verdict names a fixed-rule failure or sends the change back to the agent. A failed `Lints` status is yours to fix.
- End your turn once you push. Egregore messages you if CI fails again or a new comment arrives.
- End every comment you post on the git forge with this text:

{{agent_marker}}

{{decisions}}
