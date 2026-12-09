---
summary: Every label `egregore sync` creates, with its scope and meaning.
tags: [egregore/forge]
---
# Labels

`egregore sync` creates and reconciles the following labels on every managed repository. On GitHub, an issue's stage is its native status, so no label carries a stage (see [[Forge and tracker contract#Stage]]). `egregore sync` on GitHub also retires the old stage labels (see [[sync, diagnose, brief, tally]]). The labels below are markers.

| Label | Scope | Meaning |
|---|---|---|
| `egregore:under-specified` | Issue | Issue failed readiness triage and holds feedback comments |
| `egregore:review` | Pull request | Maintainer requests review triage on a fork pull request's current head commit |
| `egregore:duplicate` | Issue | An implementing agent found the issue already solved on the default branch and closed it without new work. See [[Already-solved issues]] |
| `p0`, `p1`, `p2`, `p3` | Issue | Priority from urgent (`p0`) to low (`p3`). Unlabelled issues sort last |

GitLab and Linear repositories also sync `egregore:triage`, `egregore:implementation`, and `egregore:in-progress`, the stage labels that GitLab stores. No tracker syncs `egregore:awaiting-decision`, because the ledger holds pending decisions.
## See also

- [[Forge and tracker contract]]
- [[triage issue]]
- [[triage review]]
- [[Already-solved issues]]
- [[ask, decisions, and answer]]
