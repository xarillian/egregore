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

`egregore spec review` approves the stored revision (`--approve`), saves a new revision and approves it (`--revise <file>`), or sends the spec back to its agent (`--deny <reason>`). It refuses a revision that already has a verdict, that a newer revision replaced, or that waits for the operator on the board. `egregore spec show` prints the latest stored spec body for an issue (or for a specific `--episode`). `egregore spec pending` lists the specs that wait for a verdict, their reviewers, and how long each has waited.

## See also

- [[Spec stage]]
- [[Spec review gate]]
- [[divining]]
- [[Aeon]]
- [[Stall watch]]
- [[Comment hand-over]]
