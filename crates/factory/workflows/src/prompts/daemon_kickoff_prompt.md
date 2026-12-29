# Implement {{issue_id}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`.
Title: {{title}}

## Check whether the issue is already solved

Before changing any code, check whether `origin/{{default_branch}}` already solves this issue. Run `git fetch origin {{default_branch}}` and inspect `origin/{{default_branch}}` against every acceptance criterion. A criterion that holds only in part is not met.

If every acceptance criterion is already met, write no code and open no pull request. Write a comment listing each acceptance criterion alongside the evidence that satisfies it:

- commit
- pull request
- file
- test

Save the comment to a temporary file outside the repository and run `egregore issue resolve {{issue_arg}} --file <path>`. The command posts the comment, labels the issue as a duplicate, and closes it. Stop once it succeeds.

## Implementation

1. Load and follow `implementation-flow` at the start. Load `commit-standards` before your first commit, and load `pr-authoring` before you open the pull request.
2. If a `## Spec` section appears below, use it as your implementation pathway. Treat its file tree as a starting point, and read beyond it when the work needs it. The issue's acceptance criteria remain the source of truth for done.
3. Run the project's verification command until all checks pass.
4. Open a single pull request (a merge request on GitLab) closing {{issue_id}} with `egregore pr open`. Advisory lints from `egregore lint --base origin/{{default_branch}}` or `egregore pr open` do not block opening it. If `egregore lint` exits `2`, local lints cannot run. Do not retry: a project that runs lints in CI runs them in its `Lints` job.

## After opening

- **Keep the fingerprint marker.** `egregore pr open` appends an `egregore:fingerprint` marker to the pull request body. Preserve it on every edit, or egregore stops routing work on this pull request to you. Keep an `egregore:model-attribution` marker too when the body has one.
- **Do not optimize against review triage holds.** Classifier holds (such as `Requires maintainer review: Classifier held diff`) and size limits (`max_diff_lines` and decision-model context) route the pull request to the maintainer. Never split, trim, compress, restack, or revert in-scope work to clear a hold; doing so can put us in an invalid state so write the code that needs to exist. Fix code only when a verdict names a fixed-rule failure. A failed `Lints` status is yours to fix.
- **Never merge and never poll.** Leave the pull request open once created and end your turn immediately instead of watching CI or review triage. Egregore messages you when CI fails, review triage changes its verdict, or someone comments. Trust the system.
- **Sign git forge comments.** End every comment you post on the git forge with `{{agent_marker}}`.

{{decisions}}

## Issue description

{{description}}
