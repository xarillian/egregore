---
summary: Every label `egregore sync` creates, with its scope and meaning.
tags: [egregore/forge]
---
# Labels

`egregore sync` creates and reconciles the following labels on every managed repository. The four issue stage labels are mutually exclusive, and an issue carries exactly one of them while it is open (see [[Forge and tracker contract#Stage]]). `egregore:awaiting-decision`, `egregore:duplicate`, and the priority labels are markers that sit beside the stage.

| Label | Scope | Meaning |
|---|---|---|
| `egregore:triage` | Issue | Maintainer offers the issue for readiness triage |
| `egregore:under-specified` | Issue | Issue failed readiness triage and holds feedback comments |
| `egregore:implementation` | Issue | Issue passed readiness triage, or the maintainer skipped triage, and awaits pickup |
| `egregore:in-progress` | Issue | Issue is claimed by an active worktree and agent |
| `egregore:review` | Pull request | Maintainer requests review triage on a fork pull request's current head commit |
| `egregore:duplicate` | Issue | An implementing agent found the issue already solved on the default branch and closed it without new work. See [[Already-solved issues]] |
| `egregore:awaiting-decision` | Issue | Issue has a pending decision waiting for the maintainer |
| `p0`, `p1`, `p2`, `p3` | Issue | Priority from urgent (`p0`) to low (`p3`). Unlabelled issues sort last |

## See also

- [[Forge and tracker contract]]
- [[triage issue]]
- [[triage review]]
- [[Already-solved issues]]
- [[ask, decisions, and answer]]
