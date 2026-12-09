# Repair Failed CI on PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}` (`{{head_sha}}`).
Failing workflow: `{{workflow_name}}` (remaining failed past the configured delay with no newer run).
Failed run: {{run_url}}

Inspect the workflow failure and repository checks locally, fix the root cause on branch `{{branch}}`, run verification until passing, and push commits to update PR #{{pr_number}}. Do not open a duplicate PR.
Review triage size limits, `max_diff_lines` and the decision model's context, are hold reasons for the maintainer, not targets. Never split, trim, compress, or restack a change to fit them, and never propose doing so. A size hold means the maintainer reviews the change as it is, so leave the pull request alone.
Once you have pushed, end your turn. egregore tells you when CI fails again or a new comment arrives.
End every comment you post on the forge with `{{agent_marker}}`.

## Decisions

Read the issue and ask about every decision it leaves open before writing code for that part.
Ask at once with `egregore ask <issue> --question ... --option ... --option ... --recommendation ... --context ...` the moment a new decision comes up during the work, not at the end.
Keep working on parts the pending decision does not touch, and leave the part under decision alone until the answer arrives.
Record choices made on your own in the pull request description.
