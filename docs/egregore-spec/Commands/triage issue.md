---
summary: Scores an issue against fixed rules and classifiers when the daemon picks it up, then claims it or sends it back to the maintainer.
tags: [egregore/commands]
---
# triage issue

Usage: `egregore triage issue <owner/repo> <number> [--decision-model <name>] [--config <path>]`

On GitHub, the daemon runs it at pickup for an issue in Todo, only when a slot is free and the dispatch forecast would launch the issue (see [[Daemon reconcilers]]). Nothing triages an issue while `egregore run` is not running, and there is no way to skip triage. An issue in Backlog is neither triaged nor dispatched. On GitLab, it runs in CI on `egregore:triage` label events. Evaluates fixed rules (non-code `issueType` exclusion, empty `## Open` section), then scores `.agents/classifiers/issues/*.yml` with the chosen decision model, Jev by default (excluding bot and app comments so prior verdicts do not bias scoring). A classifier file may set its own `min_probability`, which replaces `[review].min_probability` for that classifier; `open_questions` sets 0.7. On pass, removes `egregore:under-specified` if set. On GitHub the issue stays in Todo and the daemon claims it in the same pass by moving it to In progress, so a passing issue waits in no stage of its own. On GitLab, it replaces `egregore:triage` with `egregore:implementation`. Blockers never decide the verdict and never reach the decision model, but a passing issue with open blockers gets a feedback comment, built from the tracker's blocker list, that names each blocker and says the daemon starts the issue once they all close, because pickup waits for them. The comment replaces an earlier feedback comment on GitHub and GitLab, while Linear adds a new one as it does for a failed issue. A passing issue without open blockers gets no comment. On fail, adds `egregore:under-specified`, updates a single feedback comment listing failed checks and the model's top concern, and on GitHub moves the issue to Backlog. On GitLab, it also replaces `egregore:triage`. To offer a failed GitHub issue again, move it back to Todo. The daemon triages it again at pickup and removes the label when it passes.

On Linear, a pass moves the issue to `ready_state` and a fail moves it to `not_ready_state` with a comment saying why. When `[pickup] assignee` lists both `"@daemon"` and `"@none"`, a pass on an unassigned issue also assigns it to Linear's viewer, the user the credentials belong to, in the same update. The default assignees assign nobody, and so does `assignee = ["@daemon"]`, so an unassigned issue stays out of the daemon's listing until someone assigns it to the viewer. An issue with an assignee keeps it, and a failed issue stays unassigned. Triage reads the named issue whatever its project or assignee.

## See also

- [[Jev]]
- [[triage review]]
- [[Labels]]
- [[Local decision models]]
- [[Native GitHub metadata]]
- [[Forge and tracker contract]]
