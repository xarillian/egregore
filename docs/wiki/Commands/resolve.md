---
summary: The command an implementing agent runs to close an issue it found already solved.
tags: [egregore/commands]
---
# resolve

Usage: `egregore issue resolve <issue> --file <path> [--repo-path <path>] [--ledger <path>]`

An implementing agent runs this in its worktree instead of implementing an issue the default branch already solves. See [[Already-solved issues]]. It posts the file's Markdown as a comment, adds `duplicate`, and closes the issue. The comment goes first and the close last, so a failure partway leaves the issue open.

- **GitHub:** posts a new comment, adds the label, and closes the issue with the reason `completed`.
- **GitLab:** posts a note, then adds the label and closes the issue in one update.
- **Linear:** moves the issue to its team's first workflow state of type `completed`, adding the label in the same update and keeping the issue's other labels. It reuses an `duplicate` label on the issue's team or the workspace, and creates one on the team when neither has it, because `egregore sync` never reaches Linear. A team without a completed state is an error, and the command writes nothing.

It refuses an empty comment and an issue the daemon never claimed. It records the resolution in the ledger against the repository, the issue, its current claim episode, and the worktree's branch, and writes a line to `daemon.log`.

With `EGREGORE_BOARD_SOCKET` set, as in a servitor's sandbox, the daemon runs the command and reads the branch from the servitor's worktree. It refuses a branch that names another issue or that another worktree has checked out, because cleanup later removes the worktree on the recorded branch. The limits are those of `egregore spec submit`: only the servitor's own issue, no `--ledger`, and a failure that records nothing when no daemon answers. See [[spec submit#From a servitor's sandbox]].

## See also

- [[Already-solved issues]]
- [[Labels]]
- [[Servitor sandbox]]
- [[Daemon pass]]
