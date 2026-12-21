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
- `mending`, which records friction with `egregore snag`
- `pangram`
- `pr-authoring`
- `prompting-models`
- `standup`
- `truesight`

`commands/` holds shared slash commands: `/mend` reviews recorded snags and proposes fixes, and `/test` builds a self-marking quiz from a source.

Factory agents do not read skills from the machine. Eight of these skills, the ones Egregore's own workflow names, are compiled into the `egregore` binary. Each role receives the ones its own prompts name, plus `mending`, as its baseline. The rest reach an agent only when its role's `[agents.<role>]` table lists them. See [[Agent environments]].

## See also

- [[Agent environments]]
- [[Workspace and distribution]]
- [[report]]
- [[Self-repair loops]]
