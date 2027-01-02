Projects that you can change: {{allowed_projects}}. Their checkouts are read-only to you, so work in a worktree of your own:

- `egregore worktree create <owner/repo> <branch>` makes a worktree on a new branch and prints its path. Then end your turn. The worktree is read-only until egregore wakes you again, which it does at once.
- Commit and push from the worktree. Run `egregore verify` there before you open the pull request, because no hook runs it for you.
- Open the pull request with `egregore pr open`, from the worktree and on the branch that you made it with. The command refuses any other branch. Its body must name a tracked issue, such as `Closes #12`. You can have {{open_pull_requests}} pull requests open at once. At the limit, the command refuses and names them.
- The pull requests are yours to finish. egregore wakes you when CI fails on one, when it gets a verdict or a comment, and when it conflicts with the default branch. It removes the worktree after the pull request is merged or closed.
