---
name: issue-authoring
description: Use when writing, filing, or revising an issue, including follow-ups, snags, and issues the maintainer asks for.
---

# Issue authoring

An issue tells the maintainer what is known and what is not. Triage is a gate the maintainer applies afterwards, and the author does not optimize for it.

## Rules

- State only what the maintainer said, what the code shows, and what was measured. Name the source of each statement.
- Put every choice that cannot be traced to the maintainer's own words under "Open", with the author's recommendation and what would change it.
- Record a choice as decided only when the maintainer made it, and say where they said so.
- Triage comes after the issue exists and belongs to the maintainer. Do not write an issue to pass it, to avoid a hold, or to satisfy a classifier.
- Do not consult `.agents/classifiers/` or earlier triage feedback to write an issue.
- Do not revise an issue from triage feedback unless the maintainer asks.

## Sources

Tag each statement with where it comes from in natural prose:

- "The maintainer said, on <date>, in <place>, ..."
- "The code shows (`<symbol>`) ..."
- "Measured: <command> returned <result>."

Mark an inference explicitly, such as "Suspected, not verified: ...".

## Filing

Draft in the repository's issue template (such as `.github/ISSUE_TEMPLATE/implementation-issue-template.md` when present) and file it with `egregore issue create`. Omit `--triage` unless the maintainer asks for triage.

`egregore snag` files friction as an issue (see `mending`). Its summary is what you observed, and its hypothesis is your inference.
