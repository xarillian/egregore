---
summary: How agents ask the maintainer for a decision and how the answer returns to them.
tags: [egregore/commands]
---
# ask, decisions, and answer

Commands: `egregore decision ask`, `egregore decision list`, and `egregore decision answer`

Agents ask the maintainer for decisions through `egregore decision ask <issue> --question <text> --why <text> --option <text> --option <text>... --recommendation <text> [--context <text>] [--repo-path <path>] [--ledger <path>]`. Every decision is local to its specific issue and does not carry over across issues, and follows one scheme: the question, the issue, why it has to be decided now, the options, and the recommendation. `--why` is required, and the issue's link and title are fetched and stored with the decision when it is asked. It requires `HC_TERMINAL_ID`, records the pending decision in the ledger with the project, issue, asking terminal, and timestamp, prints the decision ID, and returns immediately without waiting. Running outside an `hc` terminal fails. Implementing and CI-repair agents decide implementation, tooling, and verification choices themselves and note non-obvious ones in the pull request description rather than recording them in the ledger. A change departs from an acceptance criterion when the maintainer, reading only the acceptance criteria and the Decided section, would be surprised by what the software does; if only the code would surprise them, it does not. Agents ask before changing or dropping what an acceptance criterion or Decided item says, and list the answered change under `## Differences from the issue`. They also ask about a genuine product or behavioral ambiguity in what the issue, its Decided section, and the specification ask for. They never ask about behavior no criterion asks for: they avoid adding it, and when the change needs it they list it under `## Differences from the issue` for review triage to hold. Other choices, such as names, layout, tests, or wording, they make without asking.

An agent asks to change a guardrailed file with `egregore decision ask <issue> --file <path> <reason> [--file <path> <reason>]... [--context <text>]`, one `--file` per file, in place of a question and options. Each path must name one file inside the checkout: a directory or a glob pattern is refused with a message asking the agent to name the files, and nothing is recorded. The maintainer approves or refuses the request with a note.

`egregore decision list [--all] [--ledger <path>]` lists pending decisions oldest first, one line each with ID, project, issue, age, and question (`--all` includes answered decisions and their answers). `--since <RFC 3339 time>` keeps only decisions asked or answered at or after that time, which is how the demiurge's watch reads only what changed. `egregore decision history [--find <text>]` lists answered decisions with the newest answer first, and `--find` keeps the decision with that number or those whose question or answer holds every word. `--format json` prints either listing with the scheme's parts and the issue, pull request, and agent links the [[Daemon interface]] reads. `egregore decision show <id> [--ledger <path>]` prints one decision in full.

`egregore decision answer <id> <text> [--ledger <path>]` records the answer and its timestamp, then sends one message with the decision ID, question, and answer to the asking terminal with `hc send`. `egregore decision answer <id> --verdict approve|refuse [note]` answers an approval request; the agent receives "Approved." or "Refused." followed by the note. Text answers to an approval request and verdicts on a decision are refused. If that terminal is gone, the command keeps the answer, marks the decision undelivered, and reports that outcome. Answering an already-answered decision fails and names when it was answered.

The commands touch no tracker. The ledger holds each pending decision, and `egregore status` lists the issues with a pending decision from it.

## See also

- [[Notifications and decisions]]
- [[Daemon interface]]
- [[Demiurge]]
- [[status]]
- [[SQLite ledger]]
