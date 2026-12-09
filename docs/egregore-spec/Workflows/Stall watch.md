---
summary: How the daemon spots an agent that stopped doing what its stage expects, nudges it, then stops it.
tags: [egregore/workflows]
---
# Stall watch

The stall watch judges each agent whose issue the daemon claimed, whether the issue is In progress or In review, by its stage and by what its session shows. `hc get` gives the terminal's state, its status message and the time that message was set, and its foreground command. The daemon keeps one activity mark per agent in the `agent_activity` table and moves it forward whenever the state, the status message, or the foreground command changes. An agent's quiet time runs from the later of its mark and its status time, so a daemon restart does not reset it.

An agent is stalled when it shows one of these for its harness's `stall_minutes`:

| Stage | Stall |
| --- | --- |
| Spec | Resting (`idle`, `done`, `error`, or no state) while its issue is claimed and no spec was submitted in the current claim episode. |
| Implement | Resting while its issue is claimed and its branch has no open pull request. |
| Repair | Resting while CI still fails on the head the daemon sent it, and no newer run of that workflow has started. |
| Any | Working (any other state) with the same status message and foreground command. |

An implementing agent that rests with an open pull request waits for CI or review and is never stalled. A repair agent rests the same way once CI passes or a newer run starts. The stall watch skips an agent the daemon launched or messaged earlier in the pass, and skips a pass whose issue, pull request, or checkout reads failed for the agent's project.

The first time it sees a stall, the daemon sends the agent one `hc send` message. The message names the agent's stage and issue or pull request, what the daemon saw, the step its stage expects (`egregore spec submit` or `--blocked`, opening a pull request, or pushing a CI fix), and when the daemon stops it. A resting agent gets the nudge only once it has a [[Harness slots|slot]], and until then the nudge waits for a later pass and the stop timer does not start. A working agent already holds its slot. The ledger records the nudge against the agent and the stall, so each stall gets one nudge, including across daemon restarts. A working agent that moves to a new status and sticks there is a new stall. A resting agent that answers the nudge with a few words and rests again is the same stall.

When the agent is still stalled `stall_minutes` after its nudge, the daemon stops it:

1. It closes the agent's terminal with `hc kill` and `hc rm`. From then on the agent takes no harness slot and does not hold the sleep inhibitor.
2. For a spec or implementing agent, it releases the issue. It moves a GitHub issue to Backlog, removes `egregore:in-progress` on GitLab, or moves a Linear issue to `not_ready_state`, and comments on the issue. The comment names the stage, the stall, the last status message, the foreground command, how long before the stop the nudge went out, the last commit on the agent's branch, and its pull request or the absence of one. It ends with the stopped agent's marker, so [[Comment hand-over|comment hand-over]] takes it for that agent's own comment and launches nothing. The issue waits until the maintainer marks it ready again, which on GitHub means moving it back to Todo.
3. It writes the same facts to the daemon log. A CI repair agent has no claimed issue, so its stop goes to the daemon log only.

The stall watch samples each agent once per pass, so it misses changes that come and go between two passes, and it acts up to `poll_interval_secs` after a window ends. An agent whose harness reports no status message is judged on its state and foreground command alone.

## See also

- [[Harness slots]]
- [[Usage optimization]]
- [[Comment hand-over]]
- [[Spec stage]]
- [[status]]
