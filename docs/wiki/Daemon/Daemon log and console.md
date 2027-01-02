---
summary: What daemon.log records, how each line reads, and which lines are about the daemon itself.
tags: [egregore/daemon]
---
# Daemon log and console

The daemon log is for the operator to skim. It prints one line for each change to agent work that the daemon commits to `egregore.db`, so a pass that changes nothing prints nothing. Agents query the same changes with [[state]].

The daemon appends each line to `$XDG_STATE_HOME/egregore/daemon.log`, or `~/.local/state/egregore/daemon.log` when `XDG_STATE_HOME` is unset. Each line starts with the local time in RFC 3339 form with its UTC offset. No line in the file is blank or indented, so it stays easy to grep. Egregore never rotates the log. The console prints the same lines, wrapped at 100 columns with continuation lines indented four spaces.

## How a line reads

A line names its subject, the field that changed, the old and new values, the reason in parentheses, and the project in brackets:

```text
2026-12-22T14:02:11-06:00 #42/ldthmrgp     implement: working (claude opus medium) [app]
2026-12-22T14:20:40-06:00 #42/ldthmrgp     state working → idle [app]
2026-12-22T14:20:40-06:00 PR 51            state: open (for #42) [app]
2026-12-22T14:25:41-06:00 PR 51            CI unfinished → failed (Lint in https://github.com/acme/app/actions/runs/48159287168) [app]
2026-12-22T14:30:02-06:00 list comments    fault: HTTP 404 [app]
2026-12-22T16:05:17-06:00 list comments    fault ended: failed in 19 passes [app]
```

- **Agents** appear as the issue or pull request and the sigil, such as `#42/ldthmrgp`.
- **Commit SHAs** show their first seven characters. The `changes` table holds them in full.
- **A committed change:** the daemon writes the state row and its `changes` row in one transaction and prints the line from the committed row, so the log never shows a change the database lacks.

## What gets a line

- **Runs:** an agent that launches, changes state, or ends. An agent that waits for an answer or an approval reads `blocked`, with what it waits on as the reason. An agent that was asked to stop reads `stopping` or `stopped`.
- **Pull requests:** opening, a new head, a changed CI result, a changed `Review triage` verdict, and merging or closing.
- **Waits:** work that starts waiting, waits for another reason, or stops waiting. This covers the conditions of each issue that [[Work state#Where states appear|the `waits` table keeps]], and messages held for a [[Harness slots|slot]]. A CI repair that waits out its delay also gets one line per pull request head, with the time it can start (see [[CI repair#When the delay starts]]).
- **Faults:** a failed call, once when it starts, again when its error changes, and once when it works again.
- **Labels:** each label added to or removed from an issue or pull request, naming who changed it when the forge reports it. GitHub does. GitLab and Linear do not.
- **Issues** that the tracker no longer lists.
- **Actions:** everything else the daemon does to agent work, such as a claim, a merge, a triage verdict, a spec review, a stall nudge, a request to stop or to continue, an agent or the aeon paused at its usage limit, a removed worktree, or a message to an agent.

When the system stops a process of an agent because memory ran out, the daemon logs one warning line after it tells the agent:

```text
2026-12-28T14:02:11-06:00 Told ldthmrgp that the system stopped 1 of its processes because memory ran out.
```

`egregore.db` records the count for each scope in `daemon_actions`, so a restart repeats no line. See [[Usage optimization#What an agent hears about its limits]].

When agents reach their [[Usage optimization#At the shared memory limit|shared memory limit]], the daemon logs one warning line, and one line when they are below it again:

```text
2026-12-29T14:02:11-06:00 Agents reached their shared memory limit of 15.5 GiB. No agent starts until memory is free.
2026-12-29T14:05:16-06:00 Agents are below their shared memory limit again after 3m.
```

A pull request that opened or changed while the daemon was down gets its lines on the first pass after it starts, because the daemon compares what it sees with the stored state. Label changes made while it was down get no line.

Some lines are about the daemon itself, and `egregore.db` does not hold them: startup steps and warnings, a machine config, a manifest, or the archon files of a project that were reloaded or refused (see [[run#Machine config changes]] and [[run#Manifest changes]]), a role without a context table, an unknown Herdr state, pausing or resuming, and [[Daemon pass#When no agent can start|stopping while no agent can start]] and starting again, and reaching and leaving the shared memory limit.

The daemon tells the [[Desktop window]] when the last pass ended, when the next one starts, and what is in the queue, so no line repeats them.

## Failed review triage runs

Where [[triage review#Where it runs|review triage runs in the daemon]], a judgement writes one line with its verdict, and a failure to judge or to post writes a fault line.

In CI, review triage runs outside the daemon, so the daemon reports each failed run of the `Egregore` workflow that ran for an open pull request:

- **Line:** it names the pull request, the first `Error:` line of the failed job's log when GitHub has one, and the run URL. When the run's head is still its pull request's head and carries a `Review triage` status, the line adds that status. GitHub does not say which run posted a status.
- **Subject:** a run belongs to the open pull request GitHub links to it, or else to the open pull request whose head it ran on. A run that matches nothing gets no line and is matched again on later passes.
- **Superseded:** a run gets no line when another run posted a `Review triage` status on its head after it was created. When the daemon cannot read the head's status, it records the fault and decides on the next pass.
- **Once per run:** each pass reads the newest hundred failed runs, and `daemon_actions` records each logged or superseded run ID, so a run gets at most one line across restarts.
- **Issue triage** runs in the daemon, so a workflow run started by an `issues` event gets no line.
- **GitLab:** a GitLab project gets one line, once, saying the daemon does not report its failed triage runs.

## See also

- [[state]]
- [[SQLite ledger]]
- [[Agent environments]]
- [[Daemon pass]]
- [[status]]
- [[run]]
