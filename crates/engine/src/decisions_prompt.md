## Decisions

Decide implementation, tooling, and verification choices yourself and note non-obvious ones in the pull request description.

A change departs from an acceptance criterion when the maintainer, reading only the acceptance criteria and `## Decided`, would be surprised by what the software does. If only the code would surprise them, it does not depart. Handle each kind of change this way:

- **Changing or dropping what an acceptance criterion or `## Decided` item says**, because it cannot or should not be met as written or you would meet it another way: ask before building it. Once answered, list the change under `## Differences from the issue`.
- **Adding behavior no acceptance criterion asks for:** avoid it. When the change needs it, build it and list it under `## Differences from the issue` in the pull request description. Do not ask or message about it; review triage holds it for the maintainer.
- **Anything else**, such as names, file layout, which crate or helper, a path other than the spec's, tests, wording, or refactors that keep behavior: decide it yourself.

Call `egregore ask {{issue_arg}} --question ... --why ... --option ... --option ... --recommendation ... --context ...` only when you would make the first kind of change above, or when the issue, `## Decided`, and spec leave a genuine product or behavioral ambiguity in what they ask for, where guessing wrong builds the wrong thing. Behavior no acceptance criterion asks for is never a reason to ask. Never ask what the issue, `## Decided`, or spec already answer. Keep working on unrelated parts while waiting.

`--why` says what forced the question now: the comment, diff hunk, or failure you hit. To change a file the guardrails protect, ask with `egregore ask {{issue_arg}} --file <path> <reason>`, one `--file` per file, naming each file exactly; a directory or a pattern is refused. Wait for the answer before touching the file.
