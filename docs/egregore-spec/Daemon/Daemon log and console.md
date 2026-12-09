---
summary: The daemon.log format, the per-pass console layout, and every event a pass reports.
tags: [egregore/daemon]
---
# Daemon log and console

The daemon appends each event as one line to `$XDG_STATE_HOME/egregore/daemon.log`, or `~/.local/state/egregore/daemon.log` when `XDG_STATE_HOME` is unset. Each line starts with the local time in RFC 3339 form with its UTC offset. No line in the file is blank or indented, so it stays easy to grep. Egregore never rotates the log.

The console on stdout shows the same events laid out by pass. Each pass is a block whose header is the pass's start time and the line naming the projects it polls. Every later event in the pass sits on its own line under the header, indented two spaces, and the pass summary puts each of its sentences on its own line. Lines wrap at 100 columns with continuation lines indented four spaces. A single word longer than the room left, such as a URL, takes a line of its own and may run past 100 columns. A blank line closes the block. An event outside a pass, such as one from `egregore spec submit`, prints unindented after its time.

Before it acts, a pass logs each change it observed since the previous pass, whether or not a reconciler acts on it. It watches open issues at an egregore stage, open pull requests, and the project's agent terminals, and logs these changes in this order:
- A label added to or removed from an issue or pull request, naming who changed it when the forge reports it. GitHub reports who changed a label. GitLab and Linear do not.
- An issue that is no longer listed among open egregore issues, because it closed or lost its last stage label.
- A pull request seen open for the first time, naming its branch, its head, and the issue it closes when its branch or body names one.
- A pull request whose head moved, naming the old and new head.
- A CI result that changed on a pull request head. After a head move, this line names only the new head's state, with no earlier state taken from the old head.
- A `Review triage` verdict that changed on a pull request head.
- An agent terminal that went idle, done, or into error.

Changes the daemon makes itself, such as a claim's relabelling, appear on the next pass like any other. New comments get no observed-change line, because comment hand-over already logs each one once, as handed to its agent or skipped. The first pass after the `observed_watch` table holds no row for a project records what it sees and logs no observed changes, so it logs no opened pull requests either.

After the observed changes, each agent launch, spec submission or block, issue resolve, spec handover, stall nudge, stalled agent stopped, CI repair, verdict handed to an agent, comments handed to an agent, skipped comment, pull request base change, stacked hand-over, merge, branch update, merge or update left for the next pass, branch-update notice, conflict hand-over, worktree removal, issue claim, issue release, issue relabel after a pull request closes or reopens, red-branch pause, rate limit, skipped reconciler or verdict handover, message held for a slot, waiting issue, Herdr tab left unnamed at launch or named on a later pass, and best-effort source failure gets a line naming what it acted on and why. The pass closes with `Pass complete` or `Pass failed`. `Pass complete` gives the counts and the duration, then each project's outlook, then the next pass time. The outlook lists the ready issues in queue order with their dispatch outlook or wait reason, the agents by stage (spec, implement, then repair) with the issue or pull request each works on and its state, and the open factory pull requests with their CI and `Review triage` state. A project with none of these gets a sentence saying that nothing is queued or in flight. `Pass failed` ends with `Next pass by <time>.` in loop mode and `Stopping.` with `--once`.

## See also

- [[Daemon pass]]
- [[status]]
- [[run]]
