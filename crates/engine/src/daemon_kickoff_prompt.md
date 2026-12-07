# Implement {{issue_id}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`.
Title: {{title}}

Follow `implementation-flow`, `commit-standards`, and `pr-authoring`.
Change only what the issue calls for. Leave files listed in `.agents/protected` alone unless the issue asks you to change them; when the work seems to need one anyway, ask for a decision.
Before opening the pull request, run `egregore lint --base origin/{{default_branch}}` and change the code until every lint passes. `egregore open` shows the lint results without refusing the pull request, but review triage holds a pull request while a lint fails.
Open a single pull request closing {{issue_id}} when checks pass. If review triage approves the PR and CI is green, you may merge it yourself; otherwise leave it open for the maintainer.
{{outbox}}