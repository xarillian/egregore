---
summary: Prints a read-only picture of slots, agents, queued issues, and open factory pull requests.
tags: [egregore/commands]
---
# status

Usage: `egregore status [--all] [--config <path>] [--ledger <path>]`

`egregore status` chooses its projects by the same rules as `egregore daemon run`, then refreshes the central mirrors with `ResourceSet::STATUS` (skipping closed issues, comments, and closed pull requests) without advancing mirror cursors or touching `daemon.log`. When a daemon runs, `status` queries live `agent_activity`, `held_messages`, and harness or model cooldowns from `swarm.sock` through `SwarmObserver`, falling back to an empty in-memory state when no socket responds. A `Daemon` line says whether the daemon is polling, paused, or stopped. An agent that was asked to stop shows as `stopping` while it is mid-turn and as `stopped` once it rests (see [[run#How Stop asks agents to stop]]). It prints each harness's slots with the agents holding them and whether the harness cools down, then a `Role slots` block: each `spec` and `implementation` pool entry with its limit for the hour, the agents holding it, `from harness pools` when the role has no `[[role_slots]]` entries, and `cooling down` when its harness or model cools down, followed by the live aeon's model and terminal. For each project it prints the default branch CI status, a `Pickup` line saying how many listed open issues passed the [[Pickup filter]] (unclaimed issues, since claimed ones are listed whatever the filter says), or that the project has no `[pickup]` section so `egregore daemon run` will not start, live agent terminals with their [[Fingerprints|fingerprint]] in brackets (`[no fingerprint]` for a terminal without one), model, elapsed activity, and whether each holds a slot or which conditions of its issue keep it resting, with who each one waits on (an agent the stall watch judges stalled ends its line with `stalled:` or `nudged <time> ago:` and what the daemon saw), an `In progress` line for each issue past the queue with its step and conditions (see [[Work state]], which says when an issue waits for a paused or stopped daemon to resume), the messages held for a slot with how long each has waited, stalled claims with unpushed local commits, queued issues with dispatch outlooks or their conditions, and the time left where a condition has a known end (on GitHub, the issues in Todo, and never an issue in Backlog), and open factory pull requests with CI and `Review triage` verdicts, and the `Lints` status once one is posted. Under each factory pull request, a nested line links each failed review triage run on its current head, so the line stays until a push moves the head. For a project whose review triage runs in the daemon, a `Review triage failed on #<number>` line under the `Pickup` line says why the daemon could not judge a pull request, for example because `TYPESAFE_API_KEY` is not set, until the daemon judges that head (see [[triage review#In the daemon]]). An agent paused at its harness's usage limit shows as `paused at usage limit` in place of its Herdr state. An issue whose spec agent runs shows as being specced, and a CI repair agent shows the pull request it works on. Failed calls print to stderr.

When a daemon serves the credential socket, `status` asks it which executable it started from (see [[Secrets]]). If that file has a different modification time now, for example because a new build was installed over it, `status` prints `Daemon build: older than <path>. Restart the daemon to run it.` under the `Daemon` line. A daemon that does not answer the `build` request runs a build older than the one asking, so `status` prints the same line with the path of its own executable. Without a daemon, `status` prints no such line. When the question fails, `status` prints a warning to stderr and goes on.

The last lines list the [[Archons|archons]] that the daemon supervises, from the machine config and from archon files. A retired archon is not listed. `status` names each archon file that does not load on stderr and leaves its archon out.

While agents are at their [[Usage optimization#At the shared memory limit|shared memory limit]], `status` prints `Agent memory: at the shared limit for 3m, so no agent starts` under the `Daemon` lines, with the time since the limit was reached. It reads that time from the running daemon, so without one it prints no such line.

## See also

- [[run]]
- [[Work state]]
- [[Harness slots]]
- [[Stall watch]]
- [[Daemon log and console]]
