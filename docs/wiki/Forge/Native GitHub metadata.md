---
summary: Issue types, blocking dependencies, collapsible blocks, and pull-request-to-issue linking.
tags: [egregore/forge]
---
# Native GitHub metadata

- **Issue types:** Code triage skips non-code GitHub Issue Types (`Decision`, `Research`).
- **Dependencies:** Pickup queries GitHub GraphQL `blockedBy` nodes and skips any issue with an open blocker. Issue triage names those blockers on an issue it passes, as described under `triage issue`.
- **Collapsible blocks:** `## Open` section parsing ends at the next Markdown heading, a line starting with `<details` (case-insensitive), or `+++`.
- **PR-to-issue linking:** Review triage extracts the linked issue from `Closes #N`, `Fixes #N`, or `Resolves #N` in the PR body, falling back to the branch name (`egregore/<n>-<slug>` or `feature/<n>-<slug>`).

## See also

- [[Forge and tracker contract]]
- [[triage issue]]
- [[triage review]]
- [[Spec stage]]
