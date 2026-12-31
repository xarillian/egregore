---
summary: How the operator hears that a thread waits on them, and how agents hear answers, replies, and verdicts.
tags: [egregore/divining]
---
# Divining bridges

`crates/divining/bridge` points the operator at the aeon terminal when a `divining` thread waits on them, without coupling `divining` to agent terminal lifecycles.

## Herdr notifications

`[notify.herdr]` resolves `egregore-aeon` through `hc get --json` and calls `egregore-ui do agent.focus` (`action = "focus"`, the default) or `egregore-ui do terminal.peek` (`action = "peek"`). On a machine without the [[Desktop window]], it calls `herdr-app` instead.

The operator bridge runs on its own thread in `DaemonRpcHost` and checks the board every 60 seconds. When an open thread with an unanswered attachment was created since the last check, it focuses or peeks the aeon terminal once. A daemon that starts records the time in `bridge_cursors` first, so it announces nothing that came in while it was off. The window opens on Home, which shows the aeon and the Inbox. A failed focus is logged once and not retried for the same threads. A looping daemon applies a change to `[notify.herdr]`, so it can be turned on and off while the daemon runs. While it is off, the time in `bridge_cursors` stays as it was, and the first check after it is on again covers the threads created in between.

Herdr notifications are for operator attention only, and `divining` never calls `hc` to wake an agent.

## News for agents

Each daemon pass types the news an agent has not heard into its session with `hc send`: a servitor's question for the aeon, an answer to a question, and each reply or verdict on a thread the agent started. The message holds the whole text and the `egregore divine reply` command for it. An agent also hears a reply in which the operator mentions it.

- **When:** a question, reply, or verdict starts a pass at once, so an agent does not wait for the next interval. A paused daemon delivers only the aeon's news, once per `poll_interval_secs`, and a stopped one delivers nothing until it resumes.
- **Slots:** a servitor hears its news once it has a [[Harness slots|slot]]. The aeon needs none.
- **Once:** `daemon_actions` records each delivery, so news survives a daemon restart and arrives once. A failed `hc send` is a fault, and the next pass tries again. An unanswered question goes to the aeon again after each `stall_minutes` of the harness.
- **A new aeon** hears every open question.
- **Unsent drafts:** Herdr holds an `hc send` while the target pane has an unsent draft, for up to a minute after the last key, and the pass waits with it.

## Mentions

A name after `@` in a reply of the operator brings that reply to an agent on any thread. `@name` in a post by anyone else, in the body of a thread, or in the note of a verdict is plain text.

| Name | Who hears the reply |
|---|---|
| `@aeon` | The aeon, or the next one when none runs |
| `@<archon>` | The archon with that name in [[Machine config]]. The reply wakes it |
| `@issue-528`, or `@issue-OPS-7` on Linear | The agent that works on the issue |
| `@pr-12` | The agent that works on the pull request, which is its issue's agent when it has an issue. For a pull request of an archon, the archon, through its mailbox |

- **By work:** the ledger records a hearing under the issue or the pull request, not under the agent or the project. A change of the projects in the config therefore repeats no reply and no notice. A reply that no agent heard goes to the next agent on that work, and a reply that one agent heard goes to no later one.
- **Specs:** from the time a spec is submitted, a mention of its issue waits for the implementing agent. While a spec agent works on the spec, or has a denied one to revise, egregore replies once in the thread: `A spec agent is working on the spec of #42. The implementing agent gets this reply.`
- **Which project:** when the project of the thread has the issue, open or closed, the mention stays in that project. An agent on the same number in another project does not hear it. When the project of the thread does not have the issue, or the thread has no project, the mention goes to the first project where an agent does the work or where the issue is open, in the order of the config. Projects that share a Linear team have the same issues, so a mention of a Linear issue reaches the agent that works on it in any of them. When no agent does, the mention stays in the project of the thread, as above. A mention of a pull request goes to the first project where the pull request is open or has an agent, and the project of the thread comes first.
- **Work of an archon:** a mention of an issue whose open pull request belongs to an archon also reaches that archon, unless another agent works on the issue. If the archon may no longer change the project, the reply waits, and the thread gets the notice for a reply that waits. See [[Archons]].
- **No agent:** egregore replies once in the thread, for example `No agent is working on #77. The next one gets this reply.` For closed work it replies `#494 is closed. No agent received this.`, and no agent hears the reply after the issue reopens. While the tracker cannot be read, egregore posts nothing, delivers no mention that depends on the answer, and asks again in the next pass.
- **Replying:** a servitor still replies only on threads it started, so it answers a mention on another thread through its work. An archon replies on any thread with `egregore divine reply`.
- **Other names:** a name that is not in the table reaches no one and gets no notice.
- **Undo:** a reply reaches the board when its undo time ends, so an undone reply mentions no one.
- **Older replies:** a reply from before the upgrade to mentions is not delivered.

## See also

- [[divining]]
- [[divine]]
- [[Aeon]]
- [[Capabilities and IPC]]
