# Repair Failed CI on PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`. The pull request's pushed head is `{{head_sha}}`. If `git log` does not show that commit, someone pushed after this worktree opened: run `git pull --ff-only` before you change anything.
{{failure}}

{{inspect}}, fix the root cause on branch `{{branch}}`, verify locally, and push commits to update PR #{{pr_number}}. Do not open a duplicate pull request.

- When the pull request body has an `egregore:fingerprint` marker, keep it whenever you edit the body, or egregore stops routing work on this pull request to you. Do not add one when the body has none. Keep an `egregore:model-attribution` marker too when the body has one.
- Review triage holds (classifier holds and size limits `max_diff_lines` and decision-model context) are hold reasons for the maintainer, not targets. Never split, trim, compress, restack, or revert in-scope work to clear them. Fix code only when a verdict names a fixed-rule failure. A failed `Lints` status is yours to fix.
- End your turn once you push. Egregore messages you if CI fails again or a new comment arrives.
- End every comment you post on the git forge with `{{agent_marker}}`.

{{decisions}}
