---
summary: Scores an issue against fixed rules and classifiers when the daemon picks it up, then claims it or sends it back to the maintainer.
tags: [egregore/commands]
---
# triage issue

Usage: `egregore triage issue <owner/repo> <number> [--decision-model <name>] [--config <path>]`

On GitHub, the daemon runs it at pickup for an issue in Todo, only when a slot is free and the dispatch forecast would launch the issue (see [[Daemon reconcilers]]). Nothing triages an issue while `egregore daemon run` is not running, and there is no way to skip triage. An issue in Backlog is neither triaged nor dispatched. On GitLab, it runs in CI on `egregore:triage` label events. Evaluates fixed rules (non-code `issueType` exclusion, empty `## Open` section), then scores `.agents/classifiers/issues/*.yml` with the chosen decision model, Jev by default (excluding bot and app comments so prior verdicts do not bias scoring). A classifier file may set its own `min_probability`, which replaces `[review].min_probability` for that classifier; `open_questions` sets 0.7. On pass, removes `egregore:under-specified` if set. On GitHub the issue stays in Todo and the daemon claims it in the same pass by moving it to In progress, so a passing issue waits in no stage of its own. On GitLab, it replaces `egregore:triage` with `egregore:implementation`. Blockers never decide the verdict and never reach the decision model, but a passing issue with open blockers gets a feedback comment, built from the tracker's blocker list, that names each blocker and says the daemon starts the issue once they all close, because pickup waits for them. The comment replaces an earlier feedback comment on GitHub and GitLab, while Linear adds a new one as it does for a failed issue. A passing issue without open blockers gets no comment. On fail, adds `egregore:under-specified`, updates a single feedback comment listing failed checks and the model's top concern, and on GitHub moves the issue to Backlog. On GitLab, it also replaces `egregore:triage`. To offer a failed GitHub issue again, move it back to Todo. The daemon triages it again at pickup and removes the label when it passes.

On Linear and GitLab, triage judges only an issue in the triage stage: Linear's `triage` state, or GitLab's `egregore:triage` label. For an issue outside it, the command comments that triage did not judge it and names where the issue is (for example "is in Todo, not Queued"), changes nothing else (no state move, no label change), and exits non-zero. A manual run on an issue the maintainer already moved to Todo therefore leaves it in Todo. GitHub is unchanged: it triages at pickup an issue in Todo, and a manual run on one in another status fails it as before.

`[triage] on_fail` in the manifest chooses what a failing verdict does ([[Project manifest]]). `move_and_comment`, the default, is the behavior above: move the issue back and comment. `move` moves it back and posts no comment; the reasons reach the maintainer in the daemon log line `issue triage: sent back`, and `egregore triage issue` prints them. `comment` comments and leaves the issue's status alone. On GitHub it also adds `egregore:under-specified` to the issue still in Todo, and the daemon skips a Todo issue carrying that label while `on_fail = "comment"`, so it is judged once rather than every pass; removing the label offers the issue again. On Linear the daemon does not triage at pickup, and on GitLab triage runs on label events, so neither needs a marker. `none` changes nothing on the issue: no move, no label, no comment, so a failing verdict is visible only in the daemon log and in the command's output. Because no label marks the issue as judged, an issue the daemon triages at pickup stays in Todo and is triaged again on later passes until someone edits or moves it. `egregore diagnose` reports the value as `triage-on-fail`.

Every verdict, pass or fail, leaves a line in `daemon.log`: `issue triage: ready`, `issue triage: sent back`, `issue triage: not ready, commented`, or `issue triage: not ready, left alone`, with the reasons in parentheses. The daemon writes it for a verdict it runs, and `egregore triage issue` writes the same line for a manual run, whether or not `--ledger` is passed. Where no ledger exists, as in CI, the command logs the line without recording it. A run refused for an issue outside the triage stage reaches no verdict and logs none.

On Linear, a pass moves the issue to `ready_state` and a fail moves it to `not_ready_state` with a comment saying why. When `[pickup] assignee` lists both `"@daemon"` and `"@none"`, a pass on an unassigned issue also assigns it to Linear's viewer, the user the credentials belong to, in the same update. The default assignees assign nobody, and so does `assignee = ["@daemon"]`, so an unassigned issue stays out of the daemon's listing until someone assigns it to the viewer. An issue with an assignee keeps it, and a failed issue stays unassigned. Triage reads the named issue whatever its project or assignee.

## See also

- [[Jev]]
- [[triage review]]
- [[Labels]]
- [[Local decision models]]
- [[Native GitHub metadata]]
- [[Forge and tracker contract]]
