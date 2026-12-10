# Resolve Conflicts on PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}` (`{{head_sha}}`).
Pull request #{{pr_number}} conflicts with `{{default_branch}}` at `{{default_tip}}`.

Fetch `origin`, merge `origin/{{default_branch}}` into `{{branch}}`, resolve the conflicts, run the project's `verify_cmd` until it passes, and push commits to update PR #{{pr_number}}. Do not rebase or force-push, and do not open a duplicate PR.
The pull request body ends with an `egregore:fingerprint` marker that `egregore open` wrote. Keep it whenever you edit the body: without it, egregore stops sending you work on the pull request.
End every comment you post on the forge with `{{agent_marker}}`.
