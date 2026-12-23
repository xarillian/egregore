---
summary: How a spec agent stores a spec in egregore.db and posts a spec_draft thread, or hands the issue back as blocked.
tags: [egregore/commands]
---
# spec submit

Usage:
- `egregore spec submit <issue> (--file <path> | --blocked "<reason>") [--repo-path <path>] [--ledger <path>]`
- `egregore spec review <issue> (--approve | --revise <file>) [--repo-path <path>] [--ledger <path>]`
- `egregore spec show <issue> [--episode <n>] [--repo-path <path>] [--ledger <path>]`
- `egregore spec pending [--format text|json] [--config <path>] [--ledger <path>]`

A spec agent runs `egregore spec submit` in its worktree. See [[Spec stage]]. `--file` saves the Markdown body as a new versioned row in the `divining` `specs` table inside `egregore.db` (keyed by repository, issue, claim episode, and revision) with the commit that `origin/<default_branch>` points to, posts a `spec_draft` thread on the project's board, and leaves the issue description and worktree untouched.

`--blocked` stores no spec. On GitHub, it adds `egregore:under-specified`, moves the issue to Backlog, and comments. On GitLab it moves the issue to `egregore:under-specified`, and on Linear to `not_ready_state`, and comments the reason, signed with the agent's marker so comment hand-over skips it. Either way the command writes a line to `daemon.log`. It refuses an issue the daemon never claimed.

## From a servitor's sandbox

The [[Servitor sandbox]] hides `egregore.db`, so with `EGREGORE_BOARD_SOCKET` set, `egregore spec submit` sends the repository, the issue, and the text to the daemon through that socket. The daemon runs the command on the real database, and reads the commit from the servitor's worktree itself.

- The daemon takes the command only for the issue it launched the servitor for. It refuses any other issue, or the same number in another repository, with an error that names both.
- It refuses a new spec once the claim episode's spec has a review verdict, so a servitor cannot replace the text a reviewer approved. The socket offers no way to review a spec.
- The command refuses `--ledger`, because the daemon chooses the database.
- When no daemon answers at the socket, the command fails and records nothing. It never opens a local `egregore.db`.
- When the daemon takes the command but gives no answer within two minutes, or its connection drops, the command fails and says that it may still have taken effect.

The aeon's session has the variable set too, but the daemon launched the aeon for no issue, so its socket refuses the command. Run it there without the variable: `env -u EGREGORE_BOARD_SOCKET egregore spec submit ...`. The other `egregore spec` commands ignore the variable.

`egregore spec review` records an approval (`--approve`) or saves a new revision (`--revise <file>`) and approves it. `egregore spec show` prints the latest stored spec body for an issue (or for a specific `--episode`). `egregore spec pending` lists specs waiting for the aeon's review along with the remaining review window time.

## See also

- [[Spec stage]]
- [[Servitor sandbox]]
- [[Spec review gate]]
- [[divining]]
- [[Aeon]]
- [[Stall watch]]
- [[Comment hand-over]]
