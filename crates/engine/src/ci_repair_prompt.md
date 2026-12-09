# Repair Failed CI on PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}` (`{{head_sha}}`).
Failing workflow: `{{workflow_name}}` (remaining failed past the configured delay with no newer run).
Failed run: {{run_url}}

Inspect the workflow failure and repository checks locally, fix the root cause on branch `{{branch}}`, run verification until passing, and push commits to update PR #{{pr_number}}. Do not open a duplicate PR.
Once you have pushed, end your turn. egregore tells you when CI fails again or a new comment arrives.
End every comment you post on the forge with `{{agent_marker}}`.

## Decisions

Make implementation choices yourself: internal structure, names, algorithms, error handling, tests, tooling, and any other choice that leaves user-facing behavior as the issue describes. Record each non-obvious choice and its reason in the pull request description.

Each question interrupts the maintainer, so ask only functional or product questions: a choice about user-facing behavior, scope, or a trade-off the maintainer would care about, which the issue, its `## Decided` section, and the repository's specification leave open or contradict. Ask when the question comes up, with `egregore ask <issue> --question ... --option ... --option ... --recommendation ... --context ...`.
While the answer is pending, keep working on the parts it does not touch.
