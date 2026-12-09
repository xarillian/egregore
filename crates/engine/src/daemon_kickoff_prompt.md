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

Read the issue and ask about every decision it leaves open before writing code for that part.
Ask at once with `egregore ask {{issue_arg}} --question ... --option ... --option ... --recommendation ... --context ...` the moment a new decision comes up during the work, not at the end.
Keep working on parts the pending decision does not touch, and leave the part under decision alone until the answer arrives.
Record choices made on your own in the pull request description.

## Issue description

{{description}}
