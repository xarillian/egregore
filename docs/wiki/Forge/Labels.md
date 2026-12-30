---
summary: Every label `egregore sync` creates, with its scope and meaning.
tags: [egregore/forge]
---
# Labels

`egregore sync` creates and reconciles the following labels on every managed repository. On GitHub, an issue's stage is its native status, so no label carries a stage (see [[Forge and tracker contract#Stage]]). `egregore sync` on GitHub also retires the old stage labels (see [[sync, diagnose, brief, tally]]). The labels below are markers.

The names `duplicate` and `p0` to `p3` below are defaults. A project names its own in `[labels]` (see [[#Priorities]] and [[Project manifest]]), and `egregore sync` creates the labels that the project names. It does not delete a priority label that left the list.

| Label | Scope | Meaning |
|---|---|---|
| `egregore:under-specified` | Issue | Issue failed readiness triage and holds feedback comments |
| `egregore:review` | Pull request | Maintainer requests review triage on a fork pull request's current head commit |
| `duplicate` | Issue | An implementing agent found the issue already solved on the default branch and closed it without new work. See [[Already-solved issues]] |
| `p0`, `p1`, `p2`, `p3` | Issue | The issue's priority, from the highest (`p0`) to the lowest (`p3`). See [[#Priorities]] |

GitLab repositories and projects on Linear also sync the stage labels `egregore:triage`, `egregore:implementation`, and `egregore:in-progress`. A project on Linear syncs no priority label, because it uses Linear's own priorities. Forgejo syncs only `duplicate` and the priorities, because its stages live in the ledger. No tracker syncs `egregore:awaiting-decision`, because pending polls and file requests live on the `divining` board in `egregore.db`.

## Priorities

`[labels] priority` lists a project's priorities, highest first. Each name is a label.

```toml
[labels]
priority = ["urgent", "soon", "later"]
```

- **Length:** the list holds at least one name. Without the key, the list is `p0`, `p1`, `p2`, and `p3`.
- **Names:** no name may be blank, repeat another, or equal `labels.duplicate`.
- **Order between projects:** the daemon compares positions, and then the age of the issues. The first priority of one project ties with the first of every other, whatever their names and the lengths of their lists are.
- **Several labels:** an issue takes the highest of its priorities. An issue without one sorts after every position of every list.
- **Colors:** `egregore sync` spreads four colors over the list, from red for the highest priority to green for the lowest.

These settings take names from the list: `[pickup] priority` ([[Pickup filter]]), `[snags] repair_priority` and `improvement_priority` ([[Self-repair loops#Priority]]), `[review] thorough_priorities` ([[Spec review gate]]), and `egregore issue create --priority` ([[file and open]]).

A project on Linear uses Linear's own priorities, `Urgent`, `High`, `Medium`, and `Low`, spelled in this way in each of these settings. Its manifest may not set `labels.priority`. `egregore sync` creates no priority labels for the project and leaves existing ones in place.

`egregore config migrate` replaces the earlier keys `priority_0` to `priority_3` with the list (see [[config]]).

## See also

- [[Forge and tracker contract]]
- [[triage issue]]
- [[triage review]]
- [[Already-solved issues]]
- [[divine]]
- [[divining]]
