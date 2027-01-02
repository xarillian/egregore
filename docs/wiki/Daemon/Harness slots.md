---
summary: Which agents hold a slot on their harness and their role pool, and the order slots go to messages and launches.
tags: [egregore/daemon]
---
# Harness slots

The daemon decides which of its agents hold a slot on their harness, so an agent waiting on someone else does not keep a ready issue from starting.

- **Holding a slot:** an agent the daemon launched, a terminal with `egregore.harness`, holds one slot on its harness while it works, and from the moment the daemon messages it in a pass. An idle, done, or errored agent holds none. Its terminal stays alive and its issue stays claimed.
- **Working:** the daemon reads an agent's Herdr state. `working`, and `blocked` on a permission, question, or sign-in prompt, count as working. `idle`, `done`, `error`, and a terminal that reports no state count as resting. A state that Herdr does not document counts as resting too. The daemon log then shows a warning that names the state and the terminal, once for each terminal and state.
- **Roles:** every agent launches for a role, and each role draws its slots from its own pool. The roles are `spec`, `implementation`, `reviewer`, and `aeon`. The daemon reads an agent's role from the stage label it launched with, which never changes: `egregore.stage=spec` is `spec`, `implement` and `repair` are `implementation`, `review` is `reviewer`, and `egregore.role=aeon` is `aeon`. A ready issue launches for `spec` when its project runs the [[Spec stage]] and for `implementation` otherwise. A spec hand-over and every repair launch (CI repair, conflict hand-over, comment hand-over with no live agent) draw from `implementation`. `reviewer` has no pool. A reviewer takes a slot of the harness that the [[Adversarial review]] settings name, and only the limits of the harness and the project apply to it. A role's pool is its `[[role_slots]]` entries in config order, each a `(harness, model, effort)` with its own daytime and nighttime counts. See [[Usage optimization]]. Each entry is a pool of its own, held by the working agents of that role on that harness and model. Changing an entry's model, or the harness `default_model` an entry without a model takes, leaves agents launched before the change outside every entry until they end, and only the harness limit counts them then. The harness limit stays a hard ceiling over every role: an entry with room still waits while its harness is full.
- **Waiting agents:** an idle or done agent holds no slot. When its issue has a condition that waits on someone other than an agent, `egregore status` shows that condition on the agent's line (see [[Work state]]). The kickoff, CI repair, and comment prompts tell an agent to end its turn once it has pushed instead of watching CI, so that it gives up its slot.
- **A slot before every message:** before verdict handover, board news, a stall nudge, a stacked pull request message, a branch-update notice, a CI repair message, a conflict hand-over, comment hand-over, or the report of a review wakes an idle agent with `hc send`, the daemon grants the agent a slot on its own harness and its own role pool entry. The grant needs agents below their [[Usage optimization#At the shared memory limit|shared memory limit]], room under the project's `max_concurrent`, a free slot under the harness's limit for the hour, a harness that is not cooling down, room on the entry the agent launched on, and a `(harness, model)` that is not cooling down. A message uses the role the agent launched with, so an implementing agent that gets a CI repair message stays in the `implementation` pool, and a grant never moves an agent to another entry. An agent whose entry has left its role's pool is granted on the harness checks alone. Without all of these, the daemon holds the message. It sends nothing and records what the message is about, and why it waits, in `waits`. The next pass finds the same work and tries again, so a held CI repair or conflict hand-over costs no attempt from `[ci] max_repair_attempts`, and held comments keep the comment cursor from passing them. A held message never turns into a launch, because its agent is still alive in the checkout. `swarm`'s in-memory state (`InMemorySwarmState`) keeps the messages held in the latest pass, each with the time it was first held, and `egregore status` reads them over `swarm.sock`.
- **Order:** when slots are short, each pass hands them out in this order:
  1. agents that were asked to stop, told to continue
  2. verdict handover
  3. answers, replies, and board verdicts for servitors
  4. stall nudges to resting agents
  5. stalled sessions that go on, and the agents that replace them
  6. stacked pull request messages
  7. branch-update notices
  8. CI repair messages and launches
  9. conflict hand-over messages and launches
  10. comment hand-over messages and launches
  11. reports of [[Adversarial review|adversarial reviews]], and reviewer launches
  12. spec handovers and denied specs
  13. new issues in queue order: those that the operator [[Issue control|started]], and then by priority and age

  Tiers 2 and 6 to 10 are agents with work on an open pull request. Comments on an issue whose branch has no pull request yet share the comment tier. The merge queue's merges and branch updates wake no agent and take no slot. The order applies inside each role's pool. Harnesses and pool entries are not interchangeable for a message, so a message waiting in one pool does not stop work in another pool, or on another harness with room, from starting. When a launch finds no free entry, the issue has the condition `no_free_slot`, which names the role and each entry it skipped with the reason. The reason for a new issue counts the slots that agents hold apart from the slots planned for issues ahead of it, as in `no free claude slot (0 of 2 held, 2 planned for other issues)`.
- **A start that skips slots:** the operator can start an issue past the limits of the harness, the role, and the project. The launch takes the first entry of the role with a free slot, or else the first that is only full. A cooldown, a harness that does not start agents, and the shared memory limit still hold it, and so does a limit of 0, which turns a harness or an entry off. The harness can then run more agents than its limit, which uses up its allowance sooner and can cause a rate limit. Work that waits for a slot there waits until enough agents rest. See [[Issue control#What a start skips]].
- **A harness that does not start agents:** when a new agent does not reach `working` in time, its harness gets no more launches in that pass, and the work goes to the next entry of its role. Messages to the agents on the harness still go out. See [[Daemon pass]].
- **At the shared memory limit:** no launch and no message gets a slot, whatever is free. A launch waits with the condition `at_memory_limit`. A message is held with the reason `agents are at their shared memory limit`. An agent that already holds its slot still gets its messages. See [[Usage optimization#At the shared memory limit]].
- **Agents outside the daemon:** a terminal without `egregore.harness`, such as the maintainer's own agent in the main checkout, holds no slot, and messages to it go out without a grant. So do messages to an agent whose harness has left the config. A maintainer who types into an idle agent's terminal wakes it without a grant, and the harness can run over its limit until that agent stops. Meanwhile the daemon holds messages and dispatch for that harness.
- **Sleep:** the sleep inhibitor counts the same agents, the working ones, so a waiting agent's terminal keeps no machine awake. `keep_awake` in the [[Machine config]] decides whether the computer, the computer and its screen, or nothing stays awake. The aeon carries no `egregore.harness`, so it holds no slot and no sleep block, whatever its role pool says. See [[Aeon configuration]].

## See also

- [[Harnesses]]
- [[Usage optimization]]
- [[Daemon pass]]
- [[Stall watch]]
- [[CI repair]]
- [[Comment hand-over]]
