---
summary: The daemon.log format, the per-pass console layout, and every event a pass reports.
tags: [egregore/daemon]
---
# Daemon log and console

The daemon appends each event as one line to `$XDG_STATE_HOME/egregore/daemon.log`, or `~/.local/state/egregore/daemon.log` when `XDG_STATE_HOME` is unset. Each line starts with the local time in RFC 3339 form with its UTC offset. No line in the file is blank or indented, so it stays easy to grep. Egregore never rotates the log.

The console on stdout shows the same events laid out by pass. Each pass is a block whose header is the pass's start time and the line naming the projects it polls. Every later event in the pass sits on its own line under the header, indented two spaces, and the pass summary puts each of its sentences on its own line. Lines wrap at 100 columns with continuation lines indented four spaces. A single word longer than the room left, such as a URL, takes a line of its own and may run past 100 columns. A blank line closes the block. An event outside a pass, such as one from `egregore spec submit`, prints unindented after its time. A manifest that a looping daemon reloads or refuses gets such a line just before the pass that it affects. See [[run#Manifest changes]].

Before it acts, a pass logs each change it observed since the previous pass, whether or not a reconciler acts on it. It watches open issues at an egregore stage, open pull requests, and the project's agent terminals, and logs these changes in this order:
- A label added to or removed from an issue or pull request, naming who changed it when the forge reports it. GitHub reports who changed a label. GitLab and Linear do not. A GitHub issue's status change gets no line of its own; the issue shows up in, or drops out of, the issues the pass lists.
- An issue that is no longer listed among open egregore issues, because it closed, lost its last stage label, or moved to Backlog on GitHub.
- A pull request seen open for the first time, naming its branch, its head, and the issue it closes when its branch or body names one.
- A pull request whose head moved, naming the old and new head.
- A CI result that changed on a pull request head. After a head move, this line names only the new head's state, with no earlier state taken from the old head.
- A `Review triage` verdict that changed on a pull request head.
- An agent terminal that went idle, done, or into error.

Changes the daemon makes itself, such as a claim's status move, appear on the next pass like any other. New comments get no observed-change line, because comment hand-over already logs each one once, as handed to its agent or skipped. The first pass after the daemon starts records what it sees in `InMemoryMirrorStore` and logs no observed changes, so it logs no opened pull requests either. Live log records stream to clients through `swarm/runtime`'s `LogHub` and `LogStream` Cap'n Proto capability.

Next, the pass logs each failed run of the `Egregore` workflow that ran for an open pull request. Review triage runs in GitHub Actions, outside the daemon, so these lines are the only place the daemon log shows that a run failed, even after it posted its verdict. The line names the pull request, the job, the run URL, when the run was created, and the first `Error:` line of the failed job's log when GitHub has one. The creation time is local time in the same form as the line's own time, so a run that failed days ago does not read as one that just failed:

```text
Review triage on acme/app pull request #151 failed in https://github.com/acme/app/actions/runs/48159287168 (created 2026-12-08T14:55:02-06:00): Error: Code forge error: GraphQL errors: Resource not accessible by integration. The Review triage status on this head (success: May merge on its own) may not have taken full effect.
```

- **Job:** the daemon reports review triage runs only. Issue triage runs in the daemon, so a run started by an `issues` event, such as one from a stub that `egregore sync` has not regenerated yet, gets no line.
- **Subject:** a review triage run belongs to the open pull request GitHub links to it, or else to the open pull request whose head it ran on. A run that matches nothing gets no line and is matched again on later passes.
- **Posted verdict:** when the run's head is still its pull request's head and that head carries a `Review triage` status, the line ends by saying the status may not have taken full effect. GitHub does not say which run posted a status, so an earlier run on the same head may have posted it.
- **Superseded:** a run that a later verdict covers gets no line. That is a `Review triage` status that another run posted on the run's head after the run was created. A status links to the run that posted it, so a status the failed run posted itself does not count, and that run keeps its line. When the daemon cannot read the head's status, it logs the failed read and decides on the next pass.
- **Once per run:** each pass reads the newest hundred failed runs, whenever they were created, so a run that started before the previous pass and failed after it still gets its line. The ledger records each logged or superseded run ID in `daemon_actions`, so a run gets at most one line across passes and restarts. When the log cannot be read, the pass logs the failed read and the run's line without an error, and does not try again.
- **GitLab:** a GitLab project gets one line, once, saying the daemon does not report its failed triage runs.

After the failed triage runs, each agent launch, spec submission or block, issue resolve, spec handover, stall nudge, stalled agent stopped, CI repair, verdict handed to an agent, comments handed to an agent, skipped comment, pull request base change, stacked hand-over, merge, branch update, merge or update left for the next pass, branch-update notice, conflict hand-over, worktree removal, issue triage verdict (ready, or sent back with its reasons), issue claim, issue release, issue move after a pull request opens, closes, or reopens, red-branch pause, rate limit, agent or aeon paused at a usage limit, skipped reconciler, message held for a slot, waiting issue, Herdr tab left unnamed at launch or named on a later pass, and best-effort source failure gets a line naming what it acted on and why. A waiting issue's line counts held and planned slots separately, as in `1 of 2 held, 1 planned for another issue` (see [[Harness slots]]). Before each launch of an agent whose role has no `[agents.<role>]` table in the machine config or the manifest, the pass logs that the agent gets only the baseline, naming the project and the role, unless either table sets `no_context = true`. See [[Agent environments]]. The pass closes with `Pass complete` or `Pass failed`. `Pass complete` gives the counts and the duration, then each project's outlook, then the next pass time. The outlook lists the ready issues in queue order with their dispatch outlook or wait reason, the agents by stage (spec, implement, then repair) with the issue or pull request each works on and its state, and the open factory pull requests with their CI and `Review triage` state. A project with none of these gets a sentence saying that nothing is queued or in flight. The `rate-limited` count includes, in every pass, each harness that has an agent or the aeon paused at its usage limit and is still cooling down, and the outlook shows such an agent's state as `paused at usage limit`. `Pass failed` ends with `Next pass by <time>.` in loop mode and `Stopping.` with `--once`. When no harness can start an agent, a line after the pass says that polling stopped and until when, and another says when it starts again. See [[Daemon pass#When no agent can start]].

## See also

- [[Agent environments]]
- [[Daemon pass]]
- [[status]]
- [[run]]
