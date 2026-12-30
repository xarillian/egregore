---
summary: How the operator hears that a thread waits on them, and how agents hear answers, replies, and verdicts.
tags: [egregore/divining]
---
# Divining bridges

`crates/divining/bridge` points the operator at the aeon terminal when a `divining` thread waits on them, without coupling `divining` to agent terminal lifecycles.

## Herdr notifications

`[notify.herdr]` resolves `egregore-aeon` through `hc get --json` and calls `egregore-ui do agent.focus` (`action = "focus"`, the default) or `egregore-ui do terminal.peek` (`action = "peek"`). On a machine without the [[Desktop window]], it calls `herdr-app` instead.

The operator bridge runs on its own thread in `DaemonRpcHost` and checks the board every 60 seconds. When an open thread with an unanswered attachment was created since the last check, it focuses or peeks the aeon terminal once. The first check only records the time in `bridge_cursors`, so a board migrated from decisions does not flood the operator. A failed focus is logged once and not retried for the same threads. A looping daemon applies a change to `[notify.herdr]`, so it can be turned on and off while the daemon runs. While it is off, the time in `bridge_cursors` stays as it was, and the first check after it is on again covers the threads created in between.

Herdr notifications are for operator attention only, and `divining` never calls `hc` to wake an agent.

## News for agents

Each daemon pass types the news an agent has not heard into its session with `hc send`: a servitor's question for the aeon, an answer to a question, and each reply or verdict on a thread the agent started. The message holds the whole text and the `egregore divine reply` command for it. Text such as `@name` in a post wakes no one.

- **When:** a question, reply, or verdict starts a pass at once, so an agent does not wait for the next interval. A paused or stopped daemon delivers nothing until it resumes.
- **Slots:** a servitor hears its news once it has a [[Harness slots|slot]]. The aeon needs none.
- **Once:** `daemon_actions` records each delivery, so news survives a daemon restart and arrives once. A failed `hc send` is a fault, and the next pass tries again. An unanswered question goes to the aeon again after each `stall_minutes` of the harness.
- **A new aeon** hears every open question.
- **Unsent drafts:** Herdr holds an `hc send` while the target pane has an unsent draft, for up to a minute after the last key, and the pass waits with it.

## See also

- [[divining]]
- [[divine]]
- [[Aeon]]
- [[Capabilities and IPC]]
