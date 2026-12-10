# Repair Failed CI on PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}` (`{{head_sha}}`).
Failing workflow: `{{workflow_name}}` (remaining failed past the configured delay with no newer run).
Failed run: {{run_url}}

Inspect the workflow failure and repository checks locally, fix the root cause on branch `{{branch}}`, run verification until passing, and push commits to update PR #{{pr_number}}. Do not open a duplicate PR.
The pull request body ends with an `egregore:fingerprint` marker that `egregore open` wrote. Keep it whenever you edit the body: without it, egregore stops sending you work on the pull request.
Review triage size limits, `max_diff_lines` and the decision model's context, are hold reasons for the maintainer, not targets. Never split, trim, compress, or restack a change to fit them, and never propose doing so. A size hold means the maintainer reviews the change as it is, so leave the pull request alone.
Once you have pushed, end your turn. egregore tells you when CI fails again or a new comment arrives.
End every comment you post on the forge with `{{agent_marker}}`.

{{decisions}}
