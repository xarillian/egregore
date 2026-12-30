---
summary: How a spec agent stores a spec in egregore.db or hands the issue back as blocked, and how a reviewer rules on a spec.
tags: [egregore/commands]
---
# spec submit

Usage:
- `egregore spec submit <issue> (--file <path> | --blocked "<reason>") [--repo-path <path>] [--ledger <path>]`
- `egregore spec review <issue> (--approve | --revise <file> | --deny <reason>) [--repo-path <path>] [--ledger <path>]`
- `egregore spec show <issue> [--episode <n>] [--repo-path <path>] [--ledger <path>]`
- `egregore spec pending [--format text|json] [--config <path>] [--ledger <path>]`

A spec agent runs `egregore spec submit` in its worktree. See [[Spec stage]]. `--file` saves the Markdown body as a new versioned row in the `divining` `specs` table inside `egregore.db` (keyed by repository, issue, claim episode, and revision) with the commit that `origin/<default_branch>` points to. It leaves the issue description and worktree untouched. A spec agent whose spec was denied runs the same command for the next revision.

`--blocked` stores no spec. On GitHub, it adds `egregore:under-specified`, moves the issue to Backlog, and comments. On GitLab it moves the issue to `egregore:under-specified`, and on Linear to `not_ready_state`, and comments the reason, signed with the agent's marker so comment hand-over skips it. Either way the command writes a line to `daemon.log`. It refuses an issue the daemon never claimed.

## From a servitor's sandbox

The [[Servitor sandbox]] hides `egregore.db`, so with `EGREGORE_BOARD_SOCKET` set, `egregore spec submit` sends the repository, the issue, and the text to the daemon through that socket. The daemon runs the command on the real database, and reads the commit from the servitor's worktree itself.

- The daemon takes the command only for the issue it launched the servitor for. It refuses any other issue, or the same number in another repository, with an error that names both.
- It refuses a new spec while the claim episode's latest one is approved or waits for the operator, as the command does everywhere, so a servitor cannot replace the text a reviewer approved. After a denial it takes a new revision. The socket offers no way to review a spec.
- The command refuses `--ledger`, because the daemon chooses the database.
- When no daemon answers at the socket, the command fails and records nothing. It never opens a local `egregore.db`.
- When the daemon takes the command but gives no answer within two minutes, or its connection drops, the command fails and says that it may still have taken effect.

The aeon's session has the variable set too, but the daemon launched the aeon for no issue, so its socket refuses the command. Run it there without the variable: `env -u EGREGORE_BOARD_SOCKET egregore spec submit ...`. The other `egregore spec` commands still open the database directly, and `egregore spec review` reads the variable only to record the verdict as the aeon's.

`egregore spec review` approves the stored revision (`--approve`), saves a new revision and approves it (`--revise <file>`), or sends the spec back to its agent (`--deny <reason>`). It refuses a revision that already has a verdict, that a newer revision replaced, or that waits for the operator on the board. With `[spec] approval = "both"`, `--approve` and `--revise` put the revision on the board for the operator's approval instead of settling it, and the command says so. With `"operator"`, the command refuses every review. `egregore spec show` prints the latest stored spec body for an issue (or for a specific `--episode`). `egregore spec pending` lists the specs that wait for a verdict, their reviewers, and how long each has waited.

## See also

- [[Spec stage]]
- [[Servitor sandbox]]
- [[Spec review gate]]
- [[divining]]
- [[Aeon]]
- [[Stall watch]]
- [[Comment hand-over]]
