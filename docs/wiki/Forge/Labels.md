---
summary: Every label `egregore sync` creates, with its scope and meaning.
tags: [egregore/forge]
---
# Labels

`egregore sync` creates and reconciles the following labels on every managed repository. On GitHub, an issue's stage is its native status, so no label carries a stage (see [[Forge and tracker contract#Stage]]). `egregore sync` on GitHub also retires the old stage labels (see [[sync, diagnose, brief, tally]]). The labels below are markers.

Every name below is a default. A project renames `duplicate` and the four priority labels in `[labels]`, as `priority_0` (highest) to `priority_3` (see [[Project manifest]]), and `egregore sync` creates whatever the project names.

| Label | Scope | Meaning |
|---|---|---|
| `egregore:under-specified` | Issue | Issue failed readiness triage and holds feedback comments |
| `egregore:review` | Pull request | Maintainer requests review triage on a fork pull request's current head commit |
| `duplicate` | Issue | An implementing agent found the issue already solved on the default branch and closed it without new work. See [[Already-solved issues]] |
| `p0`, `p1`, `p2`, `p3` | Issue | Priority from urgent (`p0`) to low (`p3`). Unlabelled issues sort last |

GitLab repositories also sync `egregore:triage`, `egregore:implementation`, and `egregore:in-progress`, the stage labels GitLab stores. Forgejo syncs only `duplicate` and the priorities, because its stages live in the ledger. No tracker syncs `egregore:awaiting-decision`, because pending polls and file requests live on the `divining` board in `egregore.db`.
## See also

- [[Forge and tracker contract]]
- [[triage issue]]
- [[triage review]]
- [[Already-solved issues]]
- [[divine]]
- [[divining]]
