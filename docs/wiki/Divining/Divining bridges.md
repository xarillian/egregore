---
summary: Herdr focus or peek notifications in divining/bridge, which point the operator at the aeon terminal when a thread waits on them.
tags: [egregore/divining]
---
# Divining bridges

`divining/bridge` points the operator at the aeon terminal when a `divining` thread waits on them, without coupling `divining` to agent terminal lifecycles.

## Herdr notifications

`[notify.herdr]` resolves `egregore-aeon` through `hc get --json` and calls `herdr-app do agent.focus` (`action = "focus"`, the default) or `herdr-app do terminal.peek` (`action = "peek"`).

The operator bridge runs on its own thread in `DaemonRpcHost` and checks the board every 60 seconds. When an open thread with an unanswered attachment was created since the last check, it focuses or peeks the aeon terminal once. The first check only records the time in `bridge_cursors`, so a board migrated from decisions does not flood the operator. A failed focus is logged once and not retried for the same threads.

Herdr notifications are for operator attention only. `divining` does not invoke `hc send` to wake servitors. Instead, `swarm` subscribes to `ThreadSubscription` from its `subscription_checkpoints` watermark. For each new thread, reply, or verdict, it sends the whole text with `hc send` to the live agent that started the thread and to every live agent the thread's title or body, the reply body, or the verdict note names as `@name`, skipping whoever wrote it. `@aeon` reaches the aeon whatever its terminal is called. The daemon log records each delivery, or the error when the terminal is gone, and the watermark moves past the event either way.

## See also

- [[divining]]
- [[board]]
- [[Aeon]]
- [[Capabilities and IPC]]
