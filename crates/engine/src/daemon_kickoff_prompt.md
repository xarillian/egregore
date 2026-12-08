# Implement {{issue_id}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`.
Title: {{title}}

Follow `implementation-flow`, `commit-standards`, and `pr-authoring`.
Change only what the issue calls for. Leave files listed in `.agents/protected` alone unless the issue asks you to change them; when the work seems to need one anyway, ask for a decision.
Open a single pull request closing {{issue_id}} once the project's verification passes; the lints do not gate it. `egregore lint --base origin/{{default_branch}}` and `egregore open` show the lint results as advice. When `egregore lint` exits `2`, the lints cannot run here: do not retry it, because review triage in CI judges the lints and holds a pull request while one fails.
If review triage approves the PR and CI is green, you may merge it yourself; otherwise leave it open for the maintainer.
{{outbox}}