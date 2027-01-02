---
summary: How the daemon spots an agent that stopped doing what its stage expects, nudges it, resumes its session, and asks the operator after repeated stalls.
tags: [egregore/workflows]
---
# Stall watch

The stall watch judges each agent whose issue the daemon claimed, whether the issue is In progress or In review, by its stage and by what its session shows. `advance_activity` in `egregore-contracts` tracks the activity of the terminals, and `egregore-factory-rules` holds the checks of each stage, pull request, and CI result. `hc get` gives the terminal's state, its status message and the time that message was set, and its foreground command. An agent that asked a question or requested an approval, and has not heard the outcome, is waiting and never stalled. Its quiet time starts again when it hears the outcome (see [[divine]]). The daemon keeps one activity mark per agent in `swarm` daemon RAM (`InMemorySwarmState`) and moves it forward whenever the state, the status message, or the foreground command changes, or when the agent's transcript gets an entry. An agent's quiet time runs from the later of its mark and its status time, without the time in which memory pressure held the agent back.

An agent is stalled when it shows one of these for its harness's `stall_minutes`:

| Stage | Stall |
| --- | --- |
| Spec | Resting (`idle`, `done`, `error`, or no state) while its issue is claimed and no spec was submitted in the current claim episode. |
| Implement | Resting while its issue is claimed and its branch has no open pull request. |
| Review | Resting while its [[Adversarial review\|review]] is open and it filed no report. |
| Repair | Resting while CI still fails on the head the daemon sent it, and no newer run of that workflow has started. |
| Any | Working (any other state) with the same status message and foreground command, and no new transcript entry. |

An implementing agent that rests with an open pull request waits for CI or review and is never stalled. Neither is one that rests while its [[Adversarial review|adversarial review]] is open, nor a reviewer that is `blocked` on a question for a person. A repair agent rests the same way once CI passes or a newer run starts. The stall watch skips an agent the daemon launched or messaged earlier in the pass, and skips a pass whose issue, pull request, or checkout reads failed for the agent's project.

The first time it sees a stall, the daemon sends the agent one `hc send` message. The message names the agent's stage and issue or pull request, what the daemon saw, the step its stage expects (`egregore spec submit` or `--blocked`, `egregore review submit`, opening a pull request, or pushing a CI fix), and when the daemon closes its terminal. A resting agent gets the nudge only once it has a [[Harness slots|slot]], and until then the nudge waits for a later pass and the stop timer does not start. A working agent already holds its slot. The ledger records the nudge against the agent and the stall, so each stall gets one nudge, including across daemon restarts. A nudge in an earlier terminal does not count for a resumed session. A working agent that moves to a new status and sticks there is a new stall. A resting agent that answers the nudge with a few words and rests again is the same stall.

When the agent is still stalled `stall_minutes` after its nudge, the daemon stops it:

1. It records the stall in the ledger's `stalls` table: the reason, the step the agent owed, a report, and the last 8,000 characters of the last message in the agent's transcript. The record comes first, so a daemon that exits between the steps still follows the stall up.
2. It closes the agent's terminal with `hc kill` and `hc rm`. From then on the agent takes no harness slot and does not hold the sleep inhibitor.
3. It ends the agent's run with the outcome `stalled` and logs the stop.

The issue keeps its status and its claim, and the worktree and branch stay as they are.

## After a stop

This section covers every agent but a reviewer. A stopped reviewer is not resumed. The daemon asks the operator whether to start a new one (see [[Adversarial review#When a review cannot go on]]).

From the next pass, the stalled runs reconciler follows up each open stall. The first rule that matches decides:

| Order | Rule | What the daemon does |
|---|---|---|
| 1 | The operator sent the issue back | Waits while the issue has an open pull request and is not ready again, then ends the stall |
| 2 | The work no longer needs the agent | Ends the stall, and withdraws its question |
| 3 | The operator answered | Does what the [[#What the operator can answer\|answer]] says |
| 4 | The daemon asked, and has no answer | Waits |
| 5 | The session stalled `max_session_stalls` times, or as many agents in a row stalled on this work | Asks the operator on the board |
| 6 | The session can go on | Resumes it |
| 7 | Otherwise | Starts a new agent |

Work no longer needs the agent when its issue is no longer claimed, its pull request closed or merged, its spec was submitted, or another live agent carries its [[Fingerprints|fingerprint]]. Once the daemon has asked about a pull request, a push to it ends the stall too, and [[CI repair]] and the hand-overs decide what the new head needs. A push to the pull request of an implementing agent ends the stall in the same way until the operator answers about its issue. After that, the answer applies. The daemon ends no stall while the listing that would say so could not be read.

### Resuming the session

The daemon starts the harness again with the ID of the same session, in the same worktree and with the same model and effort. Its first message names what the daemon saw, the step the agent owes, and what the next stall does. No spec agent starts, and a resume counts neither a claim nor a repair attempt.

When the session does not start working in time, the next pass resumes it once more, because a machine under load can start it slowly. The ledger counts these timeouts, so a daemon restart adds no try. After the second timeout, a new agent takes the work over.

The session goes on only on its own harness, so it waits for a slot there even when another harness has one free. While the harness cools down, the issue has the condition `no_free_slot`.

### Starting a new agent

A session cannot go on in these cases:

- The agent reported no session, or its transcript is gone.
- The harness ended at once when the daemon tried to resume the session, or the session twice did not start working in time. The log says why. After each failed try, the daemon resumes no other session on that harness until the next pass, because a harness that hangs holds the pass up for its whole start time.
- The harness left the role's pool.
- The worktree is gone, or no longer carries the fingerprint of the work.

Then a new agent of the same stage continues from the approved spec, the branch, and the uncommitted changes in the worktree. Its prompt holds an `## Earlier agent` section with each stall and the last message of the agent before it. A new repair agent reads the state of the pull request itself, because the CI, conflicts, and threads can have changed. So does the agent that replaces an implementing agent whose issue has an open pull request, because the first agent already got the comments.

A new agent has a new session, whose count starts at zero. The daemon also counts the new agents in a row that stalled on the same work at the same stage, so sessions that can never be resumed reach the operator too. An agent that ends without a stall, or an answer of the operator, starts that row again.

### Asking the operator

`max_session_stalls` in the [[Machine config]] is `2` by default, so a session is resumed after its first stall, and the operator is asked after its second. The count comes from the ledger, so it survives a daemon restart.

The question goes on the board. It names the issue or pull request, the time and reason of each stall, the agent's last message, and a report with the stage, the last status message, the foreground command, the last commit, and the pull request. The issue has the condition `stalled_with_operator` until the operator answers.

### What the operator can answer

- **Start a new agent:** a new agent continues as above, and its prompt holds the operator's note.
- **Send it back**, for an issue: the daemon releases the issue. It moves the issue to the backlog that `[tracker] not_ready_state` names, and comments with the report and the note. The comment ends with the stopped agent's marker, so [[Comment hand-over|comment hand-over]] launches nothing for it. The issue waits until the maintainer marks it ready again, which on GitHub means moving it back to Todo. Until then, no agent works on the open pull request of the stopped agent, whether its CI fails, someone comments on it, or it conflicts. A pull request that someone opened by hand for the issue is not held. The issue has the condition `left_to_operator` meanwhile.
- **Leave it to me**, for a pull request: no agent works on the pull request until its head changes or someone comments on it after the answer. It has the condition `left_to_operator` too.
- **An answer in other words**, or an acknowledgement, does what the second option does, with the words as the note.

### What an open stall holds

Nothing else starts or messages an agent on work whose stall is open. This covers dispatch, [[CI repair]], conflict hand-over, comment hand-over, and spec hand-over. Comments wait, and reach the agent that goes on.

## What counts as a transcript entry

A Claude Code agent in the sandbox shows no status message, and its foreground command is always `bwrap`. Its transcript is the only sign that it works through a long turn.

- **Which transcript:** the `start` and `secrets` [[hook|hooks]] report the harness, the session ID, and the transcript path to the daemon through the agent's `TranscriptDesk` (see [[Capabilities and IPC]]). The daemon keeps the newest 64 sessions of each agent in RAM. After a daemon restart, the agent's next tool call reports its session again. When an agent starts under a name that was used before, the daemon forgets the sessions of the earlier agent.
- **What counts:** a tool call, a tool result, or a message from the agent. On Claude Code, the entries of the session's subagents count too, including the agents of a workflow. On Antigravity, each subagent reports its own session.
- **What does not count:** a user message, and any record that the harness writes for itself. A nudge is one of these, so it does not restart the quiet time of a silent agent.

Every 5 seconds, the running daemon reads new bytes from each session's transcript files, starting from the last 8 MiB on the first read of a file and skipping files whose size and modification time have not changed. The same read records each model that answered in the agent's own transcript (excluding subagent transcripts) for `run_models` in the [[SQLite ledger]]. A transcript that it cannot read is logged as a fault, and the other files of the session still count. An agent whose hooks could not report a session is judged on its terminal alone.

A command that runs for longer than `stall_minutes` adds no entry until it ends, so its agent is nudged, and stopped and resumed one window later. Raise `stall_minutes` for a project with longer commands.

## Time under memory pressure

An agent cannot act while the kernel holds all of its processes back for lack of memory. That time counts neither toward the quiet time nor toward the window after a nudge.

Every 5 seconds, the running daemon reads the `full` line of `memory.pressure` in each servitor's scope. When the kernel held the scope back for at least half of the time since the last reading, all of that time is left out. Below half, the agent still makes progress, so its entries show that it acts. The nudge, the log line, and the report say how much time was left out, such as `working 30m with no status message in bwrap, not counting 20m of memory pressure`.

On a machine that starts agents without scopes, such as macOS, or whose kernel has no `memory.pressure`, no time is left out. See [[Usage optimization#Memory pressure on one agent]].

## Agents asked to stop

An agent that [[run#How Stop asks agents to stop|Stop asked to stop]] is waiting: the stall watch neither nudges nor stops it, even when a nudge from before the Stop has run its window. Its stall window starts again when it is told to continue.

## Agents paused at a usage limit

An agent whose harness reached its usage limit rests until the limit resets, which can be hours away. Herdr reports it as `done` or `error`, so the Herdr adapter reads the screen of each resting agent with `hc read`. It reads the resting [[Aeon|aeon]] the same way. It never reads a terminal that is working or whose rest time Herdr does not report, since without that time it cannot resolve a reset. A line counts as a usage-limit notice only when it is among the screen's last 12 non-blank lines and opens with a rate-limit marker such as `usage limit` or `quota`, after any leading symbols and one lead-in such as `You've` or `Individual`. These rules keep an agent's own prose about limits from pausing it. The bottom-most notice or reset line wins, so an old notice left on screen after the reset is not a pause. Claude Code prints `Usage limit reset` when it resumes by itself and `Usage limit has reset` when it waits for enter.

The adapter reads the reset time from the notice: a clock time such as `at 7pm`, `7:30 am`, or `19:00`, in the zone the notice names in parentheses or else the system zone, or a countdown such as `Resets in 50m29s`. It resolves a clock time to the first instant after the agent went to rest, so a notice still on screen after its reset reads as past rather than as tomorrow's. A notice with a date, or a form the adapter does not know, has no reset time.

A paused agent whose reset time is still ahead is waiting: the stall watch neither nudges nor stops it, even when a nudge from before the pause has run its window. Once the reset time passes, or when the notice shows none, the stall watch judges the agent as usual. The first time the daemon sees a pause, it logs it and cools the agent's harness down until the reset, or for `default_cooldown_minutes` without one, so no new agent launches on it meanwhile. A pause first seen after its reset time is not recorded. A notice without a reset time is not recorded either when the ledger holds a pause from the same rest whose reset has passed. An agent that worked since then has a new rest time, so a new limit cools its harness down. The ledger records a pause by its reset time and rest time, so the pause gets one line across passes and restarts, and an agent that resumes and reaches the same limit again gets another. The daemon leaves a paused agent to resume by itself and does not move its work to another harness.

An aeon paused at its usage limit cools its harness down in the same way, because agents on that harness draw on the same allowance. The daemon finds the harness from the aeon's `egregore.aeon-harness` label. An aeon that an older build launched has no such label, so the daemon takes the one harness whose `aeon` entries run its model. When that names no single harness, the daemon logs the pause and cools nothing down. While the notice shows a reset time, each pass sets the cooldown again, so it returns after a daemon restart, unless the operator ended it. A notice without a reset time cools nothing down after a recorded reset from the same rest, as for an agent. When an agent and the aeon show different ends for one harness, the later end holds. The aeon still holds no slot, and the stall watch neither nudges nor stops it.

The operator can end a cooldown early with [[run#Ending a cooldown|`egregore daemon end-cooldown <harness>`]]. The ledger records when it ended and when it would have ended. From then on, an old notice on an agent or the aeon of that harness starts no cooldown and gets no log line. A notice is old in these cases:

- The agent went to rest at or before the end.
- The agent rested again after the end, its terminal started at or before the end, and the notice shows a reset time that matches one from before the end. The reset time matches when it is the time at which the ended cooldown would have ended, or that of a recorded pause of the same terminal. A countdown matches when it is as long as in such a pause.

Every other notice is a new limit and cools the harness down. This includes a notice without a reset time after a later rest, and any notice on a terminal that started after the end. An agent that reaches the same limit again with the same reset time shows an identical notice, so that notice counts as old.

Ending a cooldown does not wake the paused agents. The stall watch still leaves each one alone until the reset time on its screen.

The sidebar of the [[Desktop window#Sidebar|window]] shows each cooldown, and [[Daemon pass#When no agent can start|the daemon stops polling]] when no harness can start an agent.

The stall watch samples each agent once per pass, so it misses changes that come and go between two passes, and it acts up to `poll_interval_secs` after a window ends. An agent whose harness reports no status message is judged on its state, its foreground command, and its transcript.

## Archons

The daemon checks the terminal of an [[Archons|archon]] every 2 seconds while the turn of a wake runs:

- **Window:** Twice the `stall_minutes` of the harness that the archon runs on (the window before a nudge plus the window after it).
- **Progress:** A change of the terminal's state, or a new entry in the session's transcript, starts the window again.
- **Stop:** When the window ends without progress, the daemon closes the terminal, and the wake fails with an error that names the quiet time. The daemon sends no nudge. A terminal that asks the operator something, or that holds a draft of the operator, stays open.
- **Retry:** The wake is retried under the normal backoff and `max_retry_attempts`, in a new terminal that resumes the session. The next wake envelope has a `previous_error:` line that says why the last one failed.

A turn that the operator starts in the terminal has no such check, and neither has the [[Aeon|aeon]].

## See also

- [[Harness slots]]
- [[Usage optimization]]
- [[Comment hand-over]]
- [[Spec stage]]
- [[Adversarial review]]
- [[status]]
