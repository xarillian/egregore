---
summary: Scores an issue against fixed rules and classifiers, then moves it to implementation or back to the maintainer.
tags: [egregore/commands]
---
# triage issue

Usage: `egregore triage issue <owner/repo> <number> [--decision-model <name>] [--config <path>]`

Runs on `egregore:triage` label events in GitHub Actions. Evaluates fixed rules (presence of `egregore:triage`, non-code `issueType` exclusion, empty `## Open` section), then scores `.agents/classifiers/issues/*.yml` with the chosen decision model, Jev by default (excluding bot and app comments so prior verdicts do not bias scoring). A classifier file may set its own `min_probability`, which replaces `[review].min_probability` for that classifier; `open_questions` sets 0.7. On pass, replaces `egregore:triage` (and `egregore:under-specified` if set) with `egregore:implementation`. Blockers never decide the verdict and never reach the decision model, but a passing issue with open blockers gets a feedback comment, built from the tracker's blocker list, that names each blocker and says the daemon starts the issue once they all close, because pickup waits for them. The comment replaces an earlier feedback comment on GitHub and GitLab, while Linear adds a new one as it does for a failed issue. A passing issue without open blockers gets no comment. On fail, replaces `egregore:triage` with `egregore:under-specified` and updates a single feedback comment listing failed checks and the model's top concern.

On Linear, a pass moves the issue to `ready_state` and a fail moves it to `not_ready_state` with a comment saying why. With `assignee = "viewer_or_null"`, a pass on an unassigned issue also assigns it to Linear's viewer, the user the credentials belong to, in the same update. An issue with an assignee keeps it, and a failed issue stays unassigned. Triage reads the named issue whatever its project or assignee.

## Skipping issue triage

The maintainer skips issue triage by moving the issue to ready, which on GitHub means applying `egregore:implementation`. `egregore triage issue-label <owner/repo> <number> --label <name> --sender <login>` runs on the `egregore:implementation` label events that the caller stub watches. The maintainer is `[tracker] maintainer` when set, or the repository owner.

- **The maintainer's `egregore:implementation`:** stands. Egregore removes the issue's other stage labels, so the issue carries one stage.
- **Issue triage's `egregore:implementation`:** stands. Issue triage applies the label as `github-actions[bot]` with the workflow's `GITHUB_TOKEN`, and GitHub starts no workflow for that event.
- **Anyone else's `egregore:implementation`, the agent identity's included:** egregore moves the issue back to its previous stage, or to `egregore:triage` when the previous stage was not `egregore:under-specified`, and comments with the actor's name and the reason.

On GitLab and Linear, the daemon's stage guard makes the same revert on its next pass. See [[Forge and tracker contract#Stage]]. `egregore:bypass` is retired and skips nothing.

## See also

- [[Jev]]
- [[triage review]]
- [[Labels]]
- [[Local decision models]]
- [[Native GitHub metadata]]
- [[Forge and tracker contract]]
