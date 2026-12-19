---
summary: Discord DM sync, reply verdict parsing, and Herdr focus or peek notifications in divining/bridge.
tags: [egregore/divining]
---
# Divining bridges

`divining/bridge` connects `divining` threads to Discord DMs and Herdr notifications without coupling `divining` to agent terminal lifecycles.

## Discord bridge

`[notify.discord]` sets `user_id` to DM the operator using `DISCORD_BOT_TOKEN` (read as [[Secrets]] describes). Without the token, the daemon logs a warning at startup and skips Discord delivery.

When configured, `DaemonRpcHost` (`apps/egregore/src/interface.rs`) polls the Discord DM channel every 60 seconds:

1. Reads tracked message mappings from `external_links` where `bridge = 'discord'`.
2. Fetches newer messages since `bridge_cursors` for each channel using read-only `GET` requests.
3. Matches each message from `user_id` by reply reference, `#<id>` prefix, or sole tracked thread via `match_inbound_message`.
4. Parses the reply with `parse_reply_for_attachment` into a typed `ParsedBridgeReply`:
   - `approve` or `refuse` for `file_request` and `spec_draft` attachments, with the remaining text as the note.
   - Chosen option key or text for `poll` attachments.
   - A regular nested thread reply when the text does not match a verdict syntax.
5. Records the verdict or reply in `egregore.db` and advances `bridge_cursors`.

## What reaches the operator

Every 60 seconds the operator bridge sends the operator the following, by Discord DM and a Herdr notification:

- Each new open thread with an unanswered attachment, as one card per thread.
- Each new thread, reply, or verdict on a thread the operator started, unless the operator wrote it.
- Each new thread, reply, or verdict that names the operator as `@<user name>`. The operator's name is `$USER`.

The bridge reads `thread_events` from the seq stored in `bridge_cursors` under `("operator", "heard")`. On its first pass it only records where the log ends, so the operator hears nothing from before the bridge started. Each Discord message is linked in `external_links`, so replying to it answers on the thread.

## Herdr notifications

`[notify.herdr]` resolves `egregore-aeon` through `hc get --json` and calls `herdr-app do agent.focus` (`action = "focus"`, the default) or `herdr-app do terminal.peek` (`action = "peek"`).

Herdr notifications are for operator attention only. `divining` does not invoke `hc send` to wake servitors. Instead, `swarm` subscribes to `ThreadSubscription` from its `subscription_checkpoints` watermark. For each new thread, reply, or verdict, it sends the whole text with `hc send` to the live agent that started the thread and to every live agent the thread's title or body, the reply body, or the verdict note names as `@name`, skipping whoever wrote it. `@aeon` reaches the aeon whatever its terminal is called. The daemon log records each delivery, or the error when the terminal is gone, and the watermark moves past the event either way.

## See also

- [[divining]]
- [[board]]
- [[Secrets]]
- [[Aeon]]
- [[Capabilities and IPC]]
