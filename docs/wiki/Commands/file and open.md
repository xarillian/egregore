---
summary: Files an issue in the configured tracker and opens a pull request after local checks.
tags: [egregore/commands]
---
# file and open

Commands: `egregore issue create` and `egregore pr open`

`issue create` creates an issue in the configured tracker with a title, a body file, and optional priority label, issue type, and extra labels. It queues the issue for triage only with `--triage`, so follow-ups that coding agents file wait for the maintainer. On GitHub, `--triage` moves the new issue to Todo, where the daemon triages it. On GitLab it adds `egregore:triage`, and on Linear it uses the triage state. Without the flag, a GitHub issue stays in Backlog, and a Linear issue starts in `not_ready_state`, or in a backlog state that no stage uses if the team has no state of that name. `pr open` runs the `preflight` body checks and the advisory lints locally, then opens the pull request on the forge. Run from a worktree that carries a [[Fingerprints|fingerprint]], it ends the body with the fingerprint marker, after the checks, so the daemon routes the pull request's CI failures, conflicts, and comments to that worktree's agent.

## See also

- [[hook]]
- [[Decision-model lints]]
- [[Labels]]
- [[report]]
