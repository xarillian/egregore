---
summary: How agents record snags, how a snag becomes an issue, and how /mend reviews them.
tags: [egregore/ledger]
---
# Self-repair loops

Coding agents record snags with `egregore snag`. Each snag carries a `fingerprint`, `kind` (`repair` or `improvement`), `repo`, `model`, `summary`, and optional `hypothesis`. `repo` is the project that the snag is about, which `--project` names when it is not the one the agent works in. A snag that an agent sends through its socket also carries the agent's name as `reporter`. The fingerprint is a hash of the kind, the repository, and the whitespace-normalized summary, so repeat reports increment one record.

egregore files no snag as an issue unless the manifest sets `[snags] file_issues = true`, or the machine config does under `[defaults.snags]`. While it is off, snags stay in the ledger. While it is on, the first report of a fingerprint files an issue on the snag target of the project that the snag is about, unless the target is `ledger` or the report passes `--no-issue`. A `repair` snag becomes a `[self-repair]` `Bug`, and an `improvement` snag becomes a `[self-improvement]` `Enhancement`. Both carry a `snag:<kind>` label and a [[#Priority|priority]]. The issue's body comes from the `snag` [[Templates|template]]. The one that egregore ships labels the summary as the reporting agent's observation and the hypothesis as its unverified inference, and it has no acceptance criteria.

A new snag issue is not queued for triage. Where it starts depends on the tracker:

- **GitHub:** the `not_ready_state` from `[tracker]`, which is Backlog by default.
- **GitLab:** no stage label.
- **Forgejo:** under-specified. The ledger holds this stage, and no command changes it. To queue the issue, close it, wait for the daemon to release it, and reopen it.
- **Linear:** the `not_ready_state` from `[tracker]`, or the first backlog state that no stage uses if the team has no state of that name. If the team has neither, `egregore` files no issue. A team that `[snags]` names has no `not_ready_state` setting, so its snags go to the state named Backlog, or to another backlog state.

The issue waits there until someone writes its acceptance criteria and queues it. Issue triage judges it then. Because `egregore` manages itself as a project, `Review triage` judges any self-modification PR before merge.

The `/mend` command reviews the recorded snags in an interactive session and proposes fixes for the maintainer to approve.

## Priority

`[snags] repair_priority` and `improvement_priority` choose the priority of each kind of snag. The defaults are the second and the third priority, or the last one of a shorter list.

A name comes from the list of the place that the snag goes to:

- **Linear:** `Urgent`, `High`, `Medium`, or `Low`. A name from the project's own list also works, and stands for its position.
- **The project's own tracker or the ledger:** the project's [[Labels#Priorities|list of priorities]].
- **A GitHub repository that `[snags] repo` names:** the project's own list. In the project's own repository, the snag gets that name. The manifest cannot see another repository's list, so there the snag gets the label at the same position in `p0` to `p3`, and the defaults are `p1` and `p2`.

A position past the end of the destination's list gives the lowest priority. The machine config's `[defaults.snags]` refuses both keys, because priorities belong to one project.

## See also

- [[report]]
- [[Shared skills]]
- [[SQLite ledger]]
- [[Project manifest]]
- [[Templates]]
