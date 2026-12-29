---
summary: Which agents hold a slot on their harness and their role pool, and the order slots go to messages and launches.
tags: [egregore/daemon]
---
# Harness slots

The daemon decides which of its agents hold a slot on their harness, so an agent waiting on someone else does not keep a ready issue from starting.

- **Holding a slot:** an agent the daemon launched, a terminal with `egregore.harness`, holds one slot on its harness while it works, and from the moment the daemon messages it in a pass. An idle, done, or errored agent holds none. Its terminal stays alive and its issue stays claimed.
- **Working:** the daemon reads an agent's Herdr state. `working`, and `blocked` on a permission, question, or sign-in prompt, count as working. `idle`, `done`, `error`, and a terminal that reports no state count as resting. A state that Herdr does not document counts as resting too. The daemon log then shows a warning that names the state and the terminal, once for each terminal and state.
- **Roles:** every agent launches for a role, and each role draws its slots from its own pool. The roles are `spec`, `implementation`, and `aeon`. The daemon reads an agent's role from the stage label it launched with, which never changes: `egregore.stage=spec` is `spec`, `implement` and `repair` are `implementation`, and `egregore.role=aeon` is `aeon`. A ready issue launches for `spec` when its project runs the [[Spec stage]] and for `implementation` otherwise. A spec hand-over and every repair launch (CI repair, conflict hand-over, comment hand-over with no live agent) draw from `implementation`. A role's pool is its `[[role_slots]]` entries in config order, each a `(harness, model, effort)` with its own daytime and nighttime counts. See [[Usage optimization]]. Each entry is a pool of its own, held by the working agents of that role on that harness and model. Changing an entry's model, or the harness `default_model` an entry without a model takes, leaves agents launched before the change outside every entry until they end, and only the harness limit counts them then. The harness limit stays a hard ceiling over every role: an entry with room still waits while its harness is full.
- **Waiting agents:** an implementing or repair agent that is idle or done while its branch has an open pull request waits on something outside its control:
  - CI, while the head's CI runs, or after CI or the lints failed with repair attempts left, since the daemon's repair follows once the failure settles.
  - Review triage, until it posts a verdict other than `pending`.
  - The lints, when review triage passed and the project needs a `Lints` status that is not posted yet.
  - The maintainer, once review triage reaches a final verdict, once CI or the lints failed with no repair attempts left, or once the lints hold the change or could not judge it.

  The kickoff, CI repair, and comment prompts tell an agent to end its turn once it has pushed instead of watching CI, so that it gives up its slot. A spec agent, or an agent without an open pull request, holds no slot either, but it is idle rather than waiting.
- **A slot before every message:** before verdict handover, board news, a stall nudge, a stacked pull request message, a branch-update notice, a CI repair message, a conflict hand-over, or comment hand-over wakes an idle agent with `hc send`, the daemon grants the agent a slot on its own harness and its own role pool entry. The grant needs room under the project's `max_concurrent`, a free slot under the harness's limit for the hour, a harness that is not cooling down, room on the entry the agent launched on, and a `(harness, model)` that is not cooling down. A message uses the role the agent launched with, so an implementing agent that gets a CI repair message stays in the `implementation` pool, and a grant never moves an agent to another entry. An agent whose entry has left its role's pool is granted on the harness checks alone. Without all of these, the daemon holds the message. It sends nothing and records what the message is about, and why it waits, in `waits`. The next pass finds the same work and tries again, so a held CI repair or conflict hand-over costs no attempt from `[ci] max_repair_attempts`, and held comments keep the comment cursor from passing them. A held message never turns into a launch, because its agent is still alive in the checkout. `swarm`'s in-memory state (`InMemorySwarmState`) keeps the messages held in the latest pass, each with the time it was first held, and `egregore status` reads them over `swarm.sock`.
- **Order:** when slots are short, each pass hands them out in this order:
  1. verdict handover
  2. answers, replies, and board verdicts for servitors
  3. stall nudges to resting agents
  4. stacked pull request messages
  5. branch-update notices
  6. CI repair messages and launches
  7. conflict hand-over messages and launches
  8. comment hand-over messages and launches
  9. spec handovers and denied specs
  10. new issues in queue order, by priority and then age

  Tiers 1 and 4 to 8 are agents with work on an open pull request. Comments on an issue whose branch has no pull request yet share the comment tier. The merge queue's merges and branch updates wake no agent and take no slot. The order applies inside each role's pool. Harnesses and pool entries are not interchangeable for a message, so a message waiting in one pool does not stop work in another pool, or on another harness with room, from starting. A launch that finds no free entry gets a row in `waits` that names the work, the role, and each entry it skipped with the reason. The reason for a new issue counts the slots that agents hold apart from the slots planned for issues ahead of it, as in `no free claude slot (0 of 2 held, 2 planned for other issues)`.
- **Agents outside the daemon:** a terminal without `egregore.harness`, such as the maintainer's own agent in the main checkout, holds no slot, and messages to it go out without a grant. So do messages to an agent whose harness has left the config. A maintainer who types into an idle agent's terminal wakes it without a grant, and the harness can run over its limit until that agent stops. Meanwhile the daemon holds messages and dispatch for that harness.
- **Sleep:** the sleep inhibitor counts the same agents, the working ones, so a waiting agent's terminal keeps no machine awake. `keep_awake` in the [[Machine config]] decides whether the computer, the computer and its screen, or nothing stays awake. The aeon carries no `egregore.harness`, so it holds no slot and no sleep block, whatever its role pool says. See [[Aeon configuration]].

## See also

- [[Harnesses]]
- [[Usage optimization]]
- [[Daemon pass]]
- [[Stall watch]]
- [[CI repair]]
- [[Comment hand-over]]
