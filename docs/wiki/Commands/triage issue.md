---
summary: Scores an issue against fixed rules and classifiers when the daemon picks it up, then claims it or sends it back to the maintainer.
tags: [egregore/commands]
---
# triage issue

Usage: `egregore triage issue <owner/repo> <number> [--decision-model <name>] [--config <path>] [--ledger <path>]`

On GitHub and Forgejo, the daemon runs it in the queue for an issue in the [[#Outside the triage stage|triage stage]], only when a slot is free and the dispatch forecast would launch the issue (see [[Daemon reconcilers]]). When an issue fails, the daemon offers its slot to the next waiting issue in the same pass, and one pass triages at most ten issues. Nothing triages an issue while `egregore daemon run` is not running, and only a [[Issue control#What a start skips|start by the operator]] can skip triage. An issue in Backlog is neither triaged nor dispatched. On GitLab, it runs in CI on `egregore:triage` label events. Evaluates fixed rules (non-code `issueType` exclusion, empty `## Open` section), then scores `.agents/classifiers/issues/*.yml` with the chosen decision model, Jev by default (excluding bot and app comments so prior verdicts do not bias scoring). The confidence of each classifier decides what happens to the issue (see [[#Thresholds]]). On pass, removes `egregore:under-specified` if set. On GitHub the issue stays in Todo and the daemon claims it in the same pass by moving it to In progress, so a passing issue waits in no stage of its own. On GitLab, it replaces `egregore:triage` with `egregore:implementation`. Blockers never decide the verdict and never reach the decision model, but a passing issue with open blockers gets a feedback comment, built from the tracker's blocker list, that names each blocker and says the daemon starts the issue once they all close, because queue waits for them. The comment replaces an earlier feedback comment on GitHub and GitLab, while Linear adds a new one as it does for a failed issue. A passing issue without open blockers gets no comment, unless its last feedback sent it back. On GitLab and Linear, the feedback then says that it passed, because the daemon reads there whether triage still finds something wrong (see [[Work state#What waits for the operator]]). On fail, adds `egregore:under-specified`, updates a single feedback comment listing failed checks and the model's top concern, and on GitHub moves the issue to Backlog. On GitLab, it also replaces `egregore:triage`. To offer a failed GitHub issue again, move it back to Todo. The daemon triages it again in the queue and removes the label when it passes.

## Thresholds

A classifier's confidence is the summed probability of its `starts_on` choices. `thresholds` lists `at_least` values from the highest down to `0`, and the first one that the confidence reaches gives the result. `[triage] thresholds` applies to every classifier whose file has no `thresholds` of its own. The default passes at `0.8` and fails below it. `[review] thresholds` has no effect here.

| Result | What happens to the issue |
|---|---|
| `pass` | It starts. |
| `ask` | The operator decides on the board. See [[#Ask the operator]]. |
| `fail` | It goes back, as `[triage] on_fail` says. |

When the classifiers lead to different results, the strictest one applies, so an issue that one classifier fails puts no question on the board. A fixed rule fails the issue before any classifier judges it. A manifest or classifier file that still sets `min_probability` does not load, and the error says what to write in its place.

## Ask the operator

For the result `ask`, triage puts a poll on the [[divining|board]] with the reasons and two answers, `Start it` and `Send it back`. Only the operator's answer counts. An acknowledgement, or an answer in other words, sends the issue back with what the operator wrote.

- **While it waits:** the issue stays in Todo, holds no slot, and has the condition `start_with_operator` in [[state]] and in the Inbox. The question is stored in `egregore.db`, so a restart of the daemon neither loses it nor asks again.
- **Start it:** the daemon starts the issue as soon as it has a slot, without judging it again.
- **Send it back:** the issue goes back with the operator's note as the reason. When it is offered again, triage judges it again.
- **A changed issue:** the question is about the issue's title, body, and comments by people. When one of them changes, the daemon withdraws the question and judges the issue again. An answer to the earlier text has no effect. The daemon reads each waiting issue from the tracker once a pass to see this.
- **A closed or moved issue:** the daemon withdraws the question.

Triage can ask only where the daemon picks the answer up. That is on this machine, by the daemon or by hand, for a tracker whose issues the daemon triages in the queue: GitHub and Forgejo. In CI, and on GitLab and Linear, `ask` sends the issue back with a reason that says the operator has to decide.

## Outside the triage stage

Triage judges only an issue in the triage stage. The rule is the same on every tracker, whether the daemon, a person, or CI starts the triage.

| Tracker | Triage stage |
|---|---|
| GitHub | The status Todo |
| GitLab | The label `egregore:triage` |
| Forgejo | The `triage` stage in `egregore.db`, which an issue without a recorded stage also has |
| Linear | The state that `triage_state` names under `[tracker]`, `Queued` by default |

On GitLab and Forgejo, a closed issue is outside the triage stage, even when it keeps the label or the recorded stage. On GitHub, triage reads only the status, so `egregore triage issue` judges a closed issue that is still in Todo. For an issue outside the triage stage:

- **On the tracker:** nothing changes. Triage moves no status, changes no label, and posts no comment.
- **In the log:** triage records no verdict and writes one line that says where the issue is, such as ``#53 issue triage: not judged (has status `In progress`, not `Todo`) [app]``.
- **In the daemon:** the issue gives up its slot to the next waiting issue in the same pass, and it counts toward the ten issues that a pass triages.
- **From the command:** `egregore triage issue` prints where the issue is, such as ``acme/app #53 was not judged: it has status `In progress`, not `Todo`.``, and exits `1`.

Triage reads the stage when it starts, and again after the decision model answers. An issue that someone moves while the model judges it is therefore left where they put it.

## A failing verdict

`[triage] on_fail` in the manifest chooses what a failing verdict does ([[Project manifest]]). `move_and_comment`, the default, is the behavior above: move the issue back and comment. `move` moves it back and posts no comment; the reasons reach the maintainer in the daemon log line `issue triage: sent back`, and `egregore triage issue` prints them. `comment` comments and leaves the issue's status alone. On GitHub it also adds `egregore:under-specified` to the issue still in Todo, and the daemon skips a Todo issue carrying that label while `on_fail = "comment"`, so it is judged once rather than every pass; removing the label offers the issue again. On Linear the daemon does not triage in the queue, and on GitLab triage runs on label events, so neither needs a marker. `none` changes nothing on the issue: no move, no label, no comment, so a failing verdict is visible only in the daemon log and in the command's output. Because no label marks the issue as judged, an issue the daemon triages in the queue stays in Todo and is triaged again on later passes until someone edits or moves it. Such issues count toward the ten each pass triages, so ten of them at the front of the queue keep later issues from being triaged. `egregore diagnose` reports the value as `triage-on-fail`.

Every verdict, pass or fail, leaves a line in `daemon.log`: `issue triage: ready`, `issue triage: sent back`, `issue triage: not ready, commented`, `issue triage: not ready, left alone`, or `issue triage: asked the operator in <thread>`, with the reasons in parentheses. The daemon writes it for a verdict it runs, and `egregore triage issue` writes the same line for a manual run, whether or not `--ledger` is passed. A manual run records its verdict in the ledger that `--ledger` names, or in this machine's `egregore.db` when that exists. Where no ledger exists, as in CI, the command logs the line without recording it. The command exits `0` when the issue is ready, and `3` when it is not ready or when it asked the operator. A run on an issue outside the triage stage records no verdict and logs `issue triage: not judged` instead (see [[#Outside the triage stage]]).

On Linear, a pass moves the issue to `ready_state` and a fail moves it to `not_ready_state` with a comment saying why. When `[queue] assignee` lists both `"@daemon"` and `"@none"`, a pass on an unassigned issue also assigns it to Linear's viewer, the user the credentials belong to, in the same update. The default assignees assign nobody, and so does `assignee = ["@daemon"]`, so an unassigned issue stays out of the daemon's listing until someone assigns it to the viewer. An issue with an assignee keeps it, and a failed issue stays unassigned. Triage reads the named issue whatever its project or assignee.

## See also

- [[Jev]]
- [[triage review]]
- [[Labels]]
- [[Local decision models]]
- [[Native GitHub metadata]]
- [[Forge and tracker contract]]
