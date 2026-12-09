---
summary: The skills and slash commands that live in the repository and how sessions read them.
tags: [egregore/architecture]
---
# Shared skills

`skills/` is the canonical home for cross-project delivery and writing skills:

- `branch-standards`
- `commit-standards`
- `commune`
- `humanize`
- `humanize-technical`
- `implementation-flow`
- `issue-authoring`, which keeps an issue to what is known and leaves every decision to the maintainer
- `mending`, which records friction with `egregore report`
- `pangram`
- `pr-authoring`
- `prompting-models`
- `standup`
- `truesight`

`commands/` holds shared slash commands: `/mend` reviews recorded snags and proposes fixes, and `/test` builds a self-marking quiz from a source.

`~/.agents/skills` links to `skills/` so interactive sessions and factory-dispatched sessions read the same skill definitions.

## See also

- [[Workspace and distribution]]
- [[report]]
- [[Self-repair loops]]
