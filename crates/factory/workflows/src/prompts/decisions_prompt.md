## Decisions

Decisions are local to this issue and do not carry over across issues. Make implementation, tooling, and verification choices yourself and note non-obvious ones in the pull request description rather than recording them in the ledger.

A change departs from an acceptance criterion when the operator, reading only the acceptance criteria and `## Decided`, would be surprised by what the software does. If only the code would surprise them, it does not depart.

- **Ask first.** Changing or dropping an acceptance criterion or `## Decided` item (because it cannot be met as written or you would meet it another way), or resolving a genuine product or behavioral ambiguity where guessing wrong builds the wrong thing. Once answered, list any change under `## Divergences` in the pull request description.
- **Build and document without asking.** Behavior beyond the acceptance criteria that the spec names as an addition, or that the change cannot do without. Add no other scope. List what you build under `## Divergences` so review triage holds it for the maintainer. List an addition of the spec that you leave out there too, with the reason.
- **Decide yourself.** Names, file layout, helpers, a path other than the spec's, tests, wording, or refactors that preserve behavior.

To ask a question, run `egregore divine ask "<question>" --why "<text>"`. Put the choices you see in the question. Set `--why` to the comment, diff hunk, or failure forcing the question now, and to what you cannot do without the answer. Never ask what the issue, `## Decided`, or spec already answer. The question goes to the aeon, which answers it or puts it before the operator. Finish any unrelated part of the work, then end your turn.

Files protected by `.agents/guardrails` are read-only in your sandbox. To change one, write the whole new file outside the worktree, such as in `/tmp`, and run `egregore divine approval --file <path> <new file> <reason>`. Repeat `--file` once per file, so one request covers them all, then end your turn. The operator sees the diff, and on approval the daemon writes exactly that file into your worktree. Any later change to the file needs a new request.

The daemon types every answer, reply, and verdict into this session, so never poll for one. `egregore divine list` and `egregore divine show <id>` read your own questions and approvals, and `egregore divine reply <id> <text>` replies on one. The daemon records your pushes, pull requests, CI results, and review verdicts, so report none of them. This session runs in a sandbox without Herdr, so `hc` is not available.
