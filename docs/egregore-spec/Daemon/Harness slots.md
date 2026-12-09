---
summary: Which agents hold a slot on their harness, and the order slots go to messages and launches.
tags: [egregore/daemon]
---
# Harness slots

The daemon decides which of its agents hold a slot on their harness, so an agent waiting on someone else does not keep a ready issue from starting.

- **Holding a slot:** an agent the daemon launched, a terminal with `egregore.harness`, holds one slot on its harness while it works, and from the moment the daemon messages it in a pass. An idle, done, or errored agent holds none. Its terminal stays alive and its issue stays claimed.
- **Waiting agents:** an implementing or repair agent that is idle or done while its branch has an open pull request waits on something outside its control:
  - CI, while the head's CI runs, or after it failed with repair attempts left, since the daemon's repair follows once the failure settles.
  - Review triage, until it posts a verdict other than `pending`.
  - The maintainer, once review triage reaches a final verdict, or once CI failed with no repair attempts left.

  The kickoff, CI repair, and comment prompts tell an agent to end its turn once it has pushed instead of watching CI, so that it gives up its slot. A spec agent, or an agent without an open pull request, holds no slot either, but it is idle rather than waiting.
- **A slot before every message:** before verdict handover, a stall nudge, a stacked pull request message, a branch-update notice, a CI repair message, a conflict hand-over, or comment hand-over wakes an idle agent with `hc send`, the daemon grants the agent a slot on its own harness. The grant needs a free slot under the harness's limit for the hour, a harness that is not cooling down, and room under the project's `max_concurrent`. Without all three, the daemon holds the message. It sends nothing, records nothing in the ledger, and logs a `Held a message` line naming the terminal, what the message is about, and why it waits. The next pass finds the same work and tries again, so a held CI repair or conflict hand-over costs no attempt from `max_ci_repair_attempts`, and held comments keep the comment cursor from passing them. A held message never turns into a launch, because its agent is still alive in the checkout. The ledger's `held_messages` table keeps the messages held in the latest pass, each with the time it was first held, for `egregore status`.
- **Order:** when slots are short, each pass hands them out in this order:
  1. verdict handover
  2. stall nudges to resting agents
  3. stacked pull request messages
  4. branch-update notices
  5. CI repair messages and launches
  6. conflict hand-over messages and launches
  7. comment hand-over messages and launches
  8. spec handovers
  9. new issues in queue order, by priority and then age

  Tiers 1 and 3 to 7 are agents with work on an open pull request. Comments on an issue whose branch has no pull request yet share the comment tier. The merge queue's merges and branch updates wake no agent and take no slot. Harnesses are not interchangeable for a message, so a ready issue can still start on another harness with room while a message waits.
- **Agents outside the daemon:** a terminal without `egregore.harness`, such as the maintainer's own agent in the main checkout, holds no slot, and messages to it go out without a grant. So do messages to an agent whose harness has left the config. A maintainer who types into an idle agent's terminal wakes it without a grant, and the harness can run over its limit until that agent stops. Meanwhile the daemon holds messages and dispatch for that harness.
- **Sleep:** the sleep inhibitor counts the same agents, the working ones, so a waiting agent's terminal keeps no machine awake.

## See also

- [[Harnesses]]
- [[Usage optimization]]
- [[Daemon pass]]
- [[Stall watch]]
- [[CI repair]]
- [[Comment hand-over]]
