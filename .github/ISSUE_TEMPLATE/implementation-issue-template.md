---
name: Implementation issue template
about: A template to use for issues that are contained by a project and are intended
  to be implemented
title: "<<descriptive title>>"
labels: ''
assignees: xarillian

---

# Description

<<What changes and why. State this in a few sentences and in terms that already exist in the codebase, or in terms that should be in the codebase, arrive naturally with this change, and have no comparable term in the codebase.>>

# Acceptance Criteria

AC1. <<A result a reviewer can confirm from the diff, a test or a command.>>

AC2. ...

<<Add these sections only when the card needs them. Write each as a level-two heading.
Decided: a choice the maintainer made, with where they said so. Move an Open entry here once the maintainer answers it. This is explicitly not for decisions an agent has made, unless explicitly requested. These are maintainer/operator decisions about open questions, scope, or implementation.
Out of Scope: the nearest work an agent might also take on, so the change has an edge.
Open: a choice the maintainer has not made, with the author's recommendation and what would change it.>>

<details>
<summary>Notes for Agents</summary>

<<Optional hints: the types, functions and commands involved, and traps found in the code. Name things, not paths, since paths move. Questions go under Open, never here. Do not be ambiguous or leave open questions in the notes for agents.>>
</details>
