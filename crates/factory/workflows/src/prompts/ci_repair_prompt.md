# Repair Failed CI on PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}` (`{{head_sha}}`).
Failing workflow: `{{workflow_name}}` (remaining failed past the configured delay with no newer run).
Failed run: {{run_url}}{{failed_job_logs}}

Inspect the workflow failure and repository checks locally, fix the root cause on branch `{{branch}}`, verify locally, and push commits to update PR #{{pr_number}}. Do not open a duplicate pull request.

- Keep the `egregore:fingerprint` marker that `egregore pr open` wrote in the pull request body whenever you edit it, or egregore stops routing work on this pull request to you. Keep an `egregore:model-attribution` marker too when the body has one.
- Review triage holds (classifier holds and size limits `max_diff_lines` and decision-model context) are hold reasons for the maintainer, not targets. Never split, trim, compress, restack, or revert in-scope work to clear them. Fix code only when a verdict names a failing lint or fixed-rule failure.
- End your turn once you push. Egregore messages you if CI fails again or a new comment arrives.
- End every comment you post on the git forge with `{{agent_marker}}`.

{{decisions}}
