# Implement {{issue_id}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`.
Title: {{title}}

Follow `implementation-flow`, `commit-standards`, and `pr-authoring`.
Open a single pull request closing {{issue_id}} once the project's verification passes. Lints do not block pull request creation. `egregore lint --base origin/{{default_branch}}` and `egregore open` show the lint results as advice. When `egregore lint` exits `2`, the lints cannot run locally. Do not retry it, because review triage in CI judges the lints and holds a pull request while one fails.
If review triage approves the PR and CI is green, you may merge it yourself. Otherwise leave it open for the maintainer.
End every comment you post on the forge with `{{agent_marker}}`.
When the description ends in a Spec section, a spec agent wrote it as your pathway. The issue's acceptance criteria still decide what done means.

## Issue description

{{description}}
