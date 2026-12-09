# Repair Failed CI on PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}` (`{{head_sha}}`).
Failing workflow: `{{workflow_name}}` (remaining failed past the configured delay with no newer run).
Failed run: {{run_url}}

Inspect the workflow failure and repository checks locally, fix the root cause on branch `{{branch}}`, run verification until passing, and push commits to update PR #{{pr_number}}. Do not open a duplicate PR.
Once you have pushed, end your turn. egregore tells you when CI fails again or a new comment arrives.
End every comment you post on the forge with `{{agent_marker}}`.

## Decisions

Decide yourself every choice that meets the acceptance criteria without changing what the user gets: internal structure, names, algorithms, error handling, tests, tooling, and approach. Record each non-obvious choice and its reason in the pull request description. The issue already authorizes the work it describes, so carrying it out, running verification such as tests or benchmarks, and choosing how to do it need no permission.

Each question interrupts the maintainer, so ask only about a genuine ambiguity: a requirement or review comment that admits two readings, where the readings produce different user-facing behavior, give a responsibility to different components, or commit to a trade-off that is hard to reverse, and the issue, its `## Decided` section, and the repository's specification do not settle which reading is meant. A wrong guess there builds the wrong thing, while a wrong implementation choice is cheap to fix in review. Ask when the ambiguity comes up, with `egregore ask <issue> --question ... --option ... --option ... --recommendation ... --context ...`.
While the answer is pending, keep working on the parts it does not touch.
