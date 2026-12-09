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
Once the pull request is open, end your turn instead of watching CI or review triage. egregore messages you when CI fails, when review triage changes its verdict, and when someone comments.
End every comment you post on the forge with `{{agent_marker}}`.
When the description ends in a Spec section, a spec agent wrote it as your pathway. The issue's acceptance criteria still decide what done means.

## Decisions

Decide yourself every choice that meets the acceptance criteria without changing what the user gets: internal structure, names, algorithms, error handling, tests, tooling, and approach. Record each non-obvious choice and its reason in the pull request description. The issue already authorizes the work it describes, so carrying it out, running verification such as tests or benchmarks, and choosing how to do it need no permission.

Each question interrupts the maintainer, so ask only about a genuine ambiguity: a requirement or review comment that admits two readings, where the readings produce different user-facing behavior, give a responsibility to different components, or commit to a trade-off that is hard to reverse, and the issue, its `## Decided` section, and the repository's specification do not settle which reading is meant. A wrong guess there builds the wrong thing, while a wrong implementation choice is cheap to fix in review. Ask when the ambiguity comes up, with `egregore ask {{issue_arg}} --question ... --option ... --option ... --recommendation ... --context ...`.
While the answer is pending, keep working on the parts it does not touch.

## Issue description

{{description}}
