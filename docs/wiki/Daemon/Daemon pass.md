---
summary: What one pass reads and how effects apply once.
tags: [egregore/daemon]
---
# Daemon pass

Each pass reads central resource mirrors concurrently across projects into an immutable `WorldSnapshot`, computes typed `WorldDiff` transitions against the prior persisted mirror state, runs pure reconcilers over `WorldView`, and executes primitive idempotent effects:

- **Mirrors:** refresh live agent terminals, whether agents are at their [[Usage optimization#At the shared memory limit|shared memory limit]], harness cooldowns, the model cooldowns of every role pool entry, and each project's default-branch CI, open staged issues, closed unreleased issues, open pull requests (head CI, `Review triage` and `Lints` statuses, the lint report on each head whose lints failed or hold it, labels, description, mergeability, and whether a review thread is unresolved), the default branch tip and which clean merge candidates are built on it (read only when a candidate could merge or a pull request conflicts), pull requests closed since the prior pass cursor (with their descriptions), branch checkouts, managed worktrees (reusing PR state already read for matching branches), new comments on the pull requests and issues checked out locally, the newest hundred failed runs of the `Egregore` workflow, the finished runs of the failed workflow on each pull request whose [[CI repair#When the delay starts|repair delay]] could still run, the pull request under each open [[Stacked pull requests|stacked pull request]] the ledger recorded, and the `Review triage` status of each open pull request head whose ready agent may not have heard its verdict yet. For a project whose [[triage review#Where it runs|review triage runs in the daemon]], the verdict of each head comes from `egregore.db`. The pass reads the reviews and labels of each held head for the maintainer's release, and reads no failed runs. After it loads the ledger, the pass asks the tracker for the state of each mentioned issue that no agent works on in the project of its thread and that the open listing leaves out. The answer decides which project the mention goes to, so the pass reads it before it addresses the mentions to agents. After the thread has a notice, the pass asks again only while an agent or an archon in some project works on that number. See [[Divining bridges#Mentions]]. The pass then asks which issues of red or conflicting pull requests pass the [[Pickup filter]], when a repair depends on the answer. See [[Comment hand-over]]. Loop mode runs with `ReadPolicy::BestEffort`, so a failing project slice logs its failure and remaining projects continue. `--once` runs with `ReadPolicy::Strict`, so a source read failure stops the pass and exits non-zero. Mirror cursors live in daemon RAM (`InMemoryMirrorStore`), and advance per project only when that project finishes cleanly. Cooldowns and activity marks live in `swarm` daemon RAM (`InMemorySwarmState`).
- **State:** compares the agents and pull requests it observed with the `runs` and `pull_requests` tables, and commits each difference to `egregore.db` with its log line. A change made while the daemon was down is recorded on the first pass. That pass also asks the forge for the end of each pull request the table still holds as open, so a merge or close that no daemon saw is acted on once. A daemon that starts paused records that end at once, and acts on it at the first pass after a resume. If it exits before that, no later daemon acts on the end. At its end, the pass also stores the issues that each tracker updated since the last read in the `issues` table, for the [[Published tables]]. See [[SQLite ledger]].
- **Reconcilers:** pure functions returning idempotent `Intent` values without calling any forge, tracker, launcher, or SQLite store directly. The default reconcilers run in a fixed order, and that order is also the order free [[Harness slots|slots]] go in. See [[Daemon reconcilers]].
- **Executor:** applies primitive effects in order, updating an in-pass `PassOverlay` rather than mutating `WorldSnapshot`. Before each reconciler, and before each launch and message, it reads again whether agents are at their shared memory limit. Once the limit is reached, it drops the remaining intents of that reconciler, and the reconcilers that follow plan with the limit in force. The hold then lasts until the pass ends. The claim that follows a launch always goes ahead, at the memory limit and after a pause too, because the agent cannot submit its work without it. Recorded effect keys in SQLite prevent duplicate execution for the same event, including after a daemon restart. A rate-limited launch records a harness cooldown for `default_cooldown_minutes` (default `30`) and re-evaluates only the active reconciler. A launch of a new agent that ends in an error, or that does not reach `working` in time, fails and removes its terminal without cooling the harness down. After a launch that does not reach `working` in time, the executor starts no other agent on that harness until the next pass, because a harness that hangs holds the pass up for its whole start time. It evaluates the active reconciler again, so the work can take the next entry of its role in the same pass. An issue that triage sends back, asks the operator about, or finds outside the triage stage also re-evaluates the issue triage reconciler, which offers the freed slot to the next waiting issue. An agent first seen paused at its usage limit records a harness cooldown until the reset time its screen shows, or for `default_cooldown_minutes` when it shows none. An aeon paused at its usage limit cools its harness down in the same way. See [[Stall watch#Agents paused at a usage limit]]. When an effect call fails for one project, the executor logs the failure, skips that reconciler's remaining intents for that project, and leaves other projects and reconcilers running.
- **Failed triage runs:** after the observed-change lines, logs each failed `Egregore` workflow run on a tracked issue or open pull request that no earlier pass logged and no later verdict superseded, and records its run ID in `daemon_actions` so it is logged only once. A superseded run is recorded without a line. See [[Daemon log and console]].
- **Aeon news:** after the aeon check, types servitors' open questions, and replies and verdicts on the aeon's threads, into the live aeon's session. See [[Divining bridges#News for agents]].
- **Aeon watch:** then sends the live aeon a watch prompt once a `[aeon].watch_minutes` boundary after its launch has passed, and records it in `daemon_actions`. The daemon records each aeon launch there too, and counts an aeon it finds live with no launch record as launched when first seen. The operator bridge checks the board for new threads that wait on the operator every 60 seconds; see [[Divining bridges]]. See [[Aeon]].

After each pass, the daemon computes the [[Work state]] of each issue and records its conditions in the `waits` table, one row for each issue and condition. It records a message held for a slot, and a write put off because a branch moved, in rows of their own. It tells the board which threads block work, which can end a reminder (see [[divining#Reminders]]). It clears each fault that did not happen again in the pass. It rebuilds each project's dependency graph (see [[graph]]). It holds a sleep inhibitor while agent runs are active, blocking what `keep_awake` in the [[Machine config]] names (none with `"off"`). Between passes it waits `poll_interval_secs` (default `300`). While agents work or a harness cools down, the wait checks every poll step and starts the next pass early when a slot frees or a cooldown ends. A question, reply, or verdict on the board starts one early too. An error in one check of the wait is logged as a line that names the check, such as `wait for next pass: list terminals failed: ...`, and the wait goes on with its next check. Before each pass in loop mode, it reads the machine config and each project's manifest again. See [[run#Machine config changes]] and [[run#Manifest changes]].

## When no agent can start

When every harness that has slots in the current schedule window is cooling down, the daemon stops polling until one can start an agent. A harness with no slots in the window does not count, and neither does a cooldown on one model. The daemon checks after each pass and after each wait between passes. The stop ends at the earliest time at which a harness is out of cooldown and has slots, which can be when another harness's window opens. That end is fixed when the stop starts, but the stop ends at once when the operator [[run#Ending a cooldown|ends a harness's cooldown]].

The daemon logs one line when it stops and one when it starts again, and the first pass follows at once. Until then it runs no pass, so merges, branch updates, worktree cleanup, and aeon watch prompts wait too. During the stop the daemon still lists the terminals at every poll step. It holds the sleep inhibitor, as `keep_awake` decides, while any agent works, including one that resumes by itself, and it keeps the activity marks current, so the [[Stall watch|stall watch]] does not count the stop as quiet time for an agent that worked through it. A slot that frees does not end the stop.

This usage-limit stop is separate from the operator's Pause and Stop. The ledger's polling state does not change, and a pause set before or during a stop stays in force after the limit resets. Resuming with Play in the [[Desktop window]], with `r` in the [[Daemon interface]], or with `egregore daemon run` runs one pass at once, and so does a question, reply, or verdict on the board. If no agent can start after that pass, the daemon stops again. A change to the machine config also waits for that pass, so resume to apply new slots during a stop.

## While polling is paused

A paused or stopped daemon runs no pass. It observes its projects instead: it reads them and records what it sees. While paused, it also keeps the aeon running, and delivers what is due to the aeon and the [[Archons#Pause and Stop|archons]]. The first observation runs at startup, and one follows each `poll_interval_secs` after the last pass or observation. A pause that comes later than that after the last pass, such as one during a long wait, gets an observation at once.

An observation reads the same mirrors as a pass, with `ReadPolicy::BestEffort`. It writes only these:

- the agents and pull requests it saw, to the `runs` and `pull_requests` tables
- the issues that each tracker updated since the last read, to the `issues` table
- a `changes` row for each difference, each label change, and each issue that is no longer listed
- a fault for each read that failed
- which board threads block work, unless it could not read every project in full

It also rebuilds the dependency graphs and publishes the [[Work state|work states]] to `WorkViewer`, so that mods see a paused daemon's issues. A daemon that has not run a pass yet publishes both at its first observation.

It runs no reconciler and no effect, sends no servitor a message, and holds no sleep inhibitor. Of a paused daemon, it types the board news for the aeon into the aeon's session. A stopped daemon keeps that news for the next pass. It also leaves these for the next pass:

- The `waits` table stays as the last pass wrote it.
- No fault is cleared, and failed triage runs are not logged.
- Comment hand-overs and returns of issues whose pull requests closed unmerged happen after a resume. An observation does not advance the comment or closed pull request cursor, so that pass still reads from where the last pass stopped. As at any start, a daemon that has run no pass yet hands over no earlier comment.

Every 30 seconds, a paused daemon looks whether the aeon runs and whether a watch prompt is due. A thread of its own wakes the archons.

A question, reply, or verdict on the board starts neither a pass nor an early observation. Resuming starts a full pass at once.

A stopped daemon also asks working servitors to stop, once when it stops or starts and then every 30 seconds. See [[run#How Stop asks agents to stop]].

## See also

- [[run]]
- [[Daemon reconcilers]]
- [[Harness slots]]
- [[Daemon log and console]]
- [[Merge queue]]
- [[CI repair]]
- [[Comment hand-over]]
- [[Stacked pull requests]]
- [[Spec stage]]
- [[Stall watch]]
- [[Already-solved issues]]
- [[graph]]
