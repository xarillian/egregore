---
summary: The check an implementing agent makes before changing anything, and what follows when every criterion already holds.
tags: [egregore/workflows]
---
# Already-solved issues

Issues wait in the queue, and another pull request, a refactor, or the maintainer can solve one before an agent picks it up. The implementing agent's kickoff prompt tells it to check first, before it changes anything.

1. The agent fetches `origin/<default_branch>` and looks for the commit, pull request, file, or test that meets each acceptance criterion, and each addition that the approved spec names. When a criterion or an addition holds only in part, it is not met, and the agent implements the issue as usual.
2. When all of them already hold, the agent writes no code and opens no pull request. It writes a comment that lists each acceptance criterion and each addition with the commit, pull request, file, or test that meets it, and runs `egregore issue resolve`.
3. `egregore issue resolve` comments, labels the issue `duplicate`, and closes it on the tracker, then records the resolution in the ledger.
4. Closing the issue sets its GitHub status to Done, and on GitLab claim release removes `egregore:in-progress` on the next pass. `duplicate` stays. Worktree cleanup removes the worktree and its branch and closes the agent's terminal. The closed issue leaves the open-issue listing, so `egregore status` no longer shows it.

Egregore does not check the comment's evidence. A maintainer who disagrees reopens the issue and relabels it by hand.

## See also

- [[resolve]]
- [[Labels]]
- [[Daemon pass]]
