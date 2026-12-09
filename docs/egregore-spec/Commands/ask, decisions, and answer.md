---
summary: How agents ask the maintainer for a decision and how the answer returns to them.
tags: [egregore/commands]
---
# ask, decisions, and answer

Commands: `egregore ask`, `egregore decisions`, and `egregore answer`

Agents ask the maintainer for decisions through `egregore ask <issue> --question <text> --option <text> --option <text>... --recommendation <text> [--context <text>] [--repo-path <path>] [--ledger <path>]`. It requires `HC_TERMINAL_ID`, records the pending decision in the ledger with the project, issue, asking terminal, and timestamp, prints the decision ID, and returns immediately without waiting. Running outside an `hc` terminal fails. Implementing and CI-repair agents decide implementation, tooling, and verification choices themselves. A change departs from an acceptance criterion when the maintainer, reading only the acceptance criteria and the Decided section, would be surprised by what the software does; if only the code would surprise them, it does not. Agents ask before changing or dropping what an acceptance criterion or Decided item says, and list the answered change under `## Differences from the issue`. They also ask about a genuine product or behavioral ambiguity in what the issue, its Decided section, and the specification ask for. They never ask about behavior no criterion asks for: they avoid adding it, and when the change needs it they list it under `## Differences from the issue` for review triage to hold. Other choices, such as names, layout, tests, or wording, they make without asking.

`egregore decisions [--all] [--ledger <path>]` lists pending decisions oldest first, one line each with ID, project, issue, age, and question (`--all` includes answered decisions and their answers). `egregore decisions show <id> [--ledger <path>]` prints one decision in full.

`egregore answer <id> <text> [--repo-path <path>] [--config <path>] [--ledger <path>]` records the answer and its timestamp, then sends one message with the decision ID, question, and answer to the asking terminal with `hc send`. If that terminal is gone, the command keeps the answer, marks the decision undelivered, and reports that outcome. Answering an already-answered decision fails and names when it was answered.

While an issue has at least one pending decision, its tracker carries `egregore:awaiting-decision`. The first pending decision adds the label and the last answered decision removes it on GitHub, GitLab, and Linear (where the adapter creates the team label on first use without changing workflow state).

## See also

- [[Notifications and decisions]]
- [[Demiurge]]
- [[Labels]]
- [[SQLite ledger]]
