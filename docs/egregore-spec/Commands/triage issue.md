---
summary: Scores an issue against fixed rules and classifiers, then moves it to implementation or back to the maintainer.
tags: [egregore/commands]
---
# triage issue

Usage: `egregore triage issue <owner/repo> <number> [--decision-model <name>] [--config <path>]`

Runs on `egregore:triage` label events in GitHub Actions. Evaluates fixed rules (presence of `egregore:triage`, non-code `issueType` exclusion, empty `## Open` section), then scores `.agents/classifiers/issues/*.yml` with the chosen decision model, Jev by default (excluding bot and app comments so prior verdicts do not bias scoring). A classifier file may set its own `min_probability`, which replaces `[review].min_probability` for that classifier; `open_questions` sets 0.7. On pass, replaces `egregore:triage` (and `egregore:under-specified` if set) with `egregore:implementation`. Blockers never decide the verdict and never reach the decision model, but a passing issue with open blockers gets a feedback comment, built from the tracker's blocker list, that names each blocker and says the daemon starts the issue once they all close, because pickup waits for them. The comment replaces an earlier feedback comment on GitHub and GitLab, while Linear adds a new one as it does for a failed issue. A passing issue without open blockers gets no comment. On fail, replaces `egregore:triage` with `egregore:under-specified` and updates a single feedback comment listing failed checks and the model's top concern.

On Linear, a pass moves the issue to `ready_state` and a fail moves it to `not_ready_state` with a comment saying why. With `assignee = "viewer_or_null"`, a pass on an unassigned issue also assigns it to Linear's viewer, the user the credentials belong to, in the same update. An issue with an assignee keeps it, and a failed issue stays unassigned. Triage reads the named issue whatever its project or assignee.

## Skipping issue triage

`egregore triage issue-label <owner/repo> <number> --label <name> --sender <login>` runs on the other issue label events the caller stub watches. The repository owner is the maintainer.

- **The maintainer's `egregore:bypass`:** removes `egregore:bypass`, `egregore:triage`, and `egregore:under-specified`, adds `egregore:implementation`, and comments that the maintainer skipped issue triage.
- **Anyone else's `egregore:bypass`:** removes that label and comments that only the maintainer skips issue triage. The issue's other labels stay.
- **Anyone else's `egregore:implementation`:** removes it and comments that the issue goes through `egregore:triage`. The stub skips the maintainer's own `egregore:implementation`. Issue triage applies the label as `github-actions[bot]` with the workflow's `GITHUB_TOKEN`. GitHub starts no workflow for that event, and the gate would allow it anyway. Until the run removes the label, the daemon's [[Usage optimization|dispatch gating]] keeps the issue from an agent.

Skipping issue triage works on GitHub only for now: the GitLab and Linear trackers refuse `issue-label` with an error.

## See also

- [[Jev]]
- [[triage review]]
- [[Labels]]
- [[Local decision models]]
- [[Native GitHub metadata]]
- [[Forge and tracker contract]]
