# Repair Failed CI on PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}` (`{{head_sha}}`).
Failing workflow: `{{workflow_name}}` (remaining failed past the configured delay with no newer run).
Failed run: {{run_url}}

Inspect the workflow failure and repository checks locally, fix the root cause on branch `{{branch}}`, run verification until passing, and push commits to update PR #{{pr_number}}. Do not open a duplicate PR.
Review triage size limits, `max_diff_lines` and the decision model's context, are hold reasons for the maintainer, not targets. Never split, trim, compress, or restack a change to fit them, and never propose doing so. A size hold means the maintainer reviews the change as it is, so leave the pull request alone.
Once you have pushed, end your turn. egregore tells you when CI fails again or a new comment arrives.
End every comment you post on the forge with `{{agent_marker}}`.

## Decisions

Decide implementation, tooling, and verification choices yourself and note non-obvious ones in the pull request description.

A change departs from an acceptance criterion when the maintainer, reading only the acceptance criteria and `## Decided`, would be surprised by what the software does. If only the code would surprise them, it does not depart. Handle each kind of change this way:

- **Changing or dropping what an acceptance criterion or `## Decided` item says**, because it cannot or should not be met as written or you would meet it another way: ask before building it.
- **Adding behavior no acceptance criterion asks for:** avoid it. When the change needs it, build it and list it under `## Differences from the issue` in the pull request description. Do not ask or message about it; review triage holds it for the maintainer.
- **Anything else**, such as names, file layout, which crate or helper, a path other than the spec's, tests, wording, or refactors that keep behavior: decide it yourself.

Call `egregore ask <issue> --question ... --option ... --option ... --recommendation ... --context ...` only when you would make the first kind of change above, or when the issue, `## Decided`, and spec leave a genuine product or behavioral ambiguity where guessing wrong builds the wrong thing. Never ask what the issue, `## Decided`, or spec already answer. Keep working on unrelated parts while waiting.
