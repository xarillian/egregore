# Resolve Conflicts on PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}` (`{{head_sha}}`).
Pull request #{{pr_number}} conflicts with `{{default_branch}}` at `{{default_tip}}`.

Fetch `origin`, merge `origin/{{default_branch}}` into `{{branch}}`, resolve the conflicts, run the project's `verify_cmd` until it passes, and push commits to update PR #{{pr_number}}. Do not rebase or force-push, and do not open a duplicate PR.
End every comment you post on the forge with `{{agent_marker}}`.
