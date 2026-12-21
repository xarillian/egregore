---
summary: How the daemon moves a pull request stacked on another when the one underneath merges or closes.
tags: [egregore/workflows]
---
# Stacked pull requests

A factory pull request can build on another that has not merged yet. Its base is the other pull request's head branch instead of the project's default branch. The pull request is stacked, and the one whose head is its base sits underneath it.

Each pass records in the ledger every open factory pull request whose base is the head branch of another open factory pull request, with that base. A pull request that targets a long-lived branch such as `develop` is not stacked, so its base never moves. The ledger keeps one row per base a pull request was stacked on, so a pull request moved one level down a stack still hears of the merge that moved it while its agent is busy. The ledger keeps it because GitHub moves a stacked pull request onto the default branch only when someone deletes the merged branch, and after that nothing on the pull request says it was ever stacked. The daemon does not rely on that deletion, so the result does not depend on forge settings.

For each recorded pull request that is still open, the daemon asks the forge for the pull request underneath:

- **It merged.** The daemon changes the stacked pull request's base to the merged pull request's own base, as GitHub does when it deletes a merged branch. A stack of three settles one level at a time. When the forge has already made the change, the daemon skips it. It then tells the agent carrying the stacked pull request's [[Fingerprints|fingerprint]], with `hc send`, which pull request merged, its merge commit SHA, and the new base, that work held for it can go on, and that egregore will bring the new base into its branch or ask it to resolve conflicts.
- **It closed without merging.** The base stays, and the daemon tells the agent that the pull request underneath closed unmerged.
- **Someone restacked it by hand.** The stacked pull request targets a third branch. The daemon leaves it alone, and a later row tracks the new base when it is another factory pull request's head.

Each merge or close hands over once per stacked pull request, across daemon restarts too, because its effect key names the recorded base, the pull request underneath, and how it ended. A busy agent hears on a later pass, and so does an idle agent whose harness has no [[Harness slots|slot]] to give, or an agent stopped on an error once the maintainer resumes it, while the base still changes. With no live agent, or no fingerprint on the stacked pull request, the base still changes and the daemon sends nothing, so an agent started later never gets a stale message. Each base change and each message writes a daemon log line naming the project, both pull requests, and the reason. `egregore status` makes none of these forge calls.

A stacked pull request opened and settled between two passes is never recorded. Bringing the new base into the stacked branch is a separate step.

## See also

- [[Merge queue]]
- [[Harness slots]]
- [[SQLite ledger]]
