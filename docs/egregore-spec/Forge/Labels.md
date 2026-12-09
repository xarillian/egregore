---
summary: Every label `egregore sync` creates, with its scope and meaning.
tags: [egregore/forge]
---
# Labels

`egregore sync` creates and reconciles the following labels on every managed repository.

| Label | Scope | Meaning |
|---|---|---|
| `egregore:triage` | Issue | Maintainer offers the issue for readiness triage |
| `egregore:under-specified` | Issue | Issue failed readiness triage and holds feedback comments |
| `egregore:implementation` | Issue | Issue passed readiness triage and awaits pickup |
| `egregore:in-progress` | Issue | Issue is claimed by an active worktree and agent |
| `egregore:review` | Pull request | Maintainer requests review triage on an external PR or current head commit |
| `egregore:bypass` | Issue, pull request | Maintainer skips issue triage on an issue, or signs off the current head commit to bypass review triage on a pull request |
| `egregore:duplicate` | Issue | An implementing agent found the issue already solved on the default branch and closed it without new work. See [[Already-solved issues]] |
| `egregore:awaiting-decision` | Issue | Issue has a pending decision waiting for the maintainer |
| `p0`, `p1`, `p2`, `p3` | Issue | Priority from urgent (`p0`) to low (`p3`). Unlabelled issues sort last |

## See also

- [[Forge and tracker contract]]
- [[triage issue]]
- [[triage review]]
- [[Already-solved issues]]
- [[ask, decisions, and answer]]
