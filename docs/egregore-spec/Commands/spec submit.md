---
summary: How a spec agent writes the spec into the issue, or hands the issue back as blocked.
tags: [egregore/commands]
---
# spec submit

Usage: `egregore spec submit <issue> (--file <path> | --blocked "<reason>") [--repo-path <path>] [--ledger <path>]`

A spec agent runs this in its worktree. See [[Spec stage]]. `--file` writes the file's Markdown where the project's `[spec] destination` says: a collapsed Spec section at the bottom of the issue description (`issue`, the default), a Markdown file in the `[spec] dir` of the main checkout, uncommitted (`file`), or both. A file is named `<YYYY-MM-DD>-<issue key>-<title slug>.md`, and a second submission rewrites the issue's file. See [[Spec stage]]. It records the submission in the ledger against the repository, the issue, its current claim episode, and the commit that `origin/<default_branch>` points to in the checkout. `--blocked` writes no spec. On GitHub, it adds `egregore:under-specified`, moves the issue to Backlog, and comments. On GitLab it moves the issue to `egregore:under-specified`, and on Linear to `not_ready_state`, and comments the reason, signed with the agent's marker so comment hand-over skips it. Either way the command writes a line to `daemon.log`. It refuses an issue the daemon never claimed.

## See also

- [[Spec stage]]
- [[Demiurge]]
- [[Stall watch]]
- [[Comment hand-over]]
