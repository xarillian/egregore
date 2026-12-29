# Resolve Conflicts on PR #{{pr_number}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`. The pull request's pushed head is `{{head_sha}}`. If `git log` does not show that commit, someone pushed after this worktree opened: run `git pull --ff-only` before you change anything.
Pull request #{{pr_number}} conflicts with `{{default_branch}}` at `{{default_tip}}`.

Commit any work left in the worktree, then run `egregore pr merge-default {{default_tip}}` to merge `{{default_branch}}` into `{{branch}}`. Do not use plain `git merge` for this: the sandbox mounts guarded files read-only, and only that command merges around them. Resolve the conflicts it lists, run the project's `verify_cmd` until it passes, commit the merge, and push commits to update PR #{{pr_number}}. Do not rebase or force-push, and do not open a duplicate pull request.
When the pull request body has an `egregore:fingerprint` marker, keep it whenever you edit the body, or egregore stops routing work on this pull request to you. Do not add one when the body has none. Keep an `egregore:model-attribution` marker too when the body has one.
End every comment you post on the git forge with `{{agent_marker}}`.
