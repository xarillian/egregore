# Implement {{issue_id}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`.
Title: {{title}}

## Before you change anything

Check whether the default branch already solves the issue. Run `git fetch origin {{default_branch}}` and read `origin/{{default_branch}}`. For each acceptance criterion, find the commit, pull request, file, or test that meets it. A criterion that holds only in part is not met.

When every criterion already holds, write no code and open no pull request. Write a comment that lists each acceptance criterion with the commit, pull request, file, or test that meets it. Save the comment to a file outside the repository and run `egregore resolve {{issue_arg}} --file <path>`. The command posts the comment, labels the issue `egregore:duplicate`, and closes it. Stop once it succeeds.

Otherwise, implement the issue as follows.

## Implementation

Follow `implementation-flow`, `commit-standards`, and `pr-authoring`.
Open a single pull request closing {{issue_id}} once the project's verification passes. Lints do not block pull request creation. `egregore lint --base origin/{{default_branch}}` and `egregore open` show the lint results as advice. When `egregore lint` exits `2`, the lints cannot run locally. Do not retry it, because review triage in CI judges the lints and passes the pull request anyway. When its verdict names a failing lint, fix what the lint names and push.
Leave the pull request open once you open it, whatever review triage decides. Never merge it.
Review triage size limits, `max_diff_lines` and the decision model's context, are hold reasons for the maintainer, not targets. Never split, trim, compress, or restack a change to fit them, and never propose doing so. A size hold means the maintainer reviews the change as it is, so leave the pull request alone.
Once the pull request is open, end your turn instead of watching CI or review triage. egregore messages you when CI fails, when review triage changes its verdict, and when someone comments.
End every comment you post on the forge with `{{agent_marker}}`.
When the description ends in a Spec section, a spec agent wrote it as your pathway. The issue's acceptance criteria still decide what done means.

## Decisions

Decide implementation, tooling, and verification choices yourself and note non-obvious ones in the pull request description.

A change departs from an acceptance criterion when the maintainer, reading only the acceptance criteria and `## Decided`, would be surprised by what the software does. If only the code would surprise them, it does not depart. Handle each kind of change this way:

- **Changing or dropping what an acceptance criterion or `## Decided` item says**, because it cannot or should not be met as written or you would meet it another way: ask before building it.
- **Adding behavior no acceptance criterion asks for:** avoid it. When the change needs it, build it and list it under `## Differences from the issue` in the pull request description. Do not ask or message about it; review triage holds it for the maintainer.
- **Anything else**, such as names, file layout, which crate or helper, a path other than the spec's, tests, wording, or refactors that keep behavior: decide it yourself.

Call `egregore ask {{issue_arg}} --question ... --option ... --option ... --recommendation ... --context ...` only when you would make the first kind of change above, or when the issue, `## Decided`, and spec leave a genuine product or behavioral ambiguity where guessing wrong builds the wrong thing. Never ask what the issue, `## Decided`, or spec already answer. Keep working on unrelated parts while waiting.

## Issue description

{{description}}
