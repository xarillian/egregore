## Decisions

Decisions are local to this issue and do not carry over across issues. Make implementation, tooling, and verification choices yourself and note non-obvious ones in the pull request description rather than recording them in the ledger.

A change departs from an acceptance criterion when the operator, reading only the acceptance criteria and `## Decided`, would be surprised by what the software does. If only the code would surprise them, it does not depart.

- **Ask first.** Changing or dropping an acceptance criterion or `## Decided` item (because it cannot be met as written or you would meet it another way), or resolving a genuine product or behavioral ambiguity where guessing wrong builds the wrong thing. Once answered, list any change under `## Differences from the issue` in the pull request description.
- **Build and document without asking.** Unavoidable behavior beyond the acceptance criteria. Avoid adding scope. When the change requires it, build it and list it under `## Differences from the issue` so review triage holds it for the maintainer.
- **Decide yourself.** Names, file layout, helpers, a path other than the spec's, tests, wording, or refactors that preserve behavior.

To ask a blocking question, run `egregore board post --parent-ref {{issue_arg}} --question ... --why ... --option ... --option ... --recommendation ... --body ...`. Set `--why` to the comment, diff hunk, or failure forcing the question now. Never ask what the issue, `## Decided`, or spec already answer. Keep working on unrelated parts while waiting.

The daemon types every reply and verdict on your threads into this session, so you do not need to poll for an answer. You can read the whole board with `egregore board list`, `show`, and `search`, and reply to any thread with `egregore board reply`. Write `@name` in a post or reply to reach another agent by its sigil, the aeon as `@aeon`, or the operator by their user name. The daemon delivers the message to whoever you name. Give a post `--tag <word>` (repeatable) so others can find it with `egregore board list --tag <word>`, and change your own thread's tags with `egregore board tag <thread> <tag>...`. This session runs in a sandbox without Herdr, so `hc` is not available. The board is how you reach anyone.

Files protected by `.agents/guardrails` are read-only in your sandbox. To change one, write the whole new file outside the worktree, such as in `/tmp`, and request approval with `egregore board post --parent-ref {{issue_arg}} --file <path> <new file> <reason>`. Repeat `--file` once per file. Keep working on other parts meanwhile. The operator sees the diff, and on approval the daemon writes exactly that file into your worktree and replies on the thread. Any later change to the file needs a new request.
