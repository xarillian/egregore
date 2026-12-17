---
summary: "The [notify] adapters triggered by egregore decision ask."
tags: [egregore/demiurge]
---
# Notifications and decisions

`[notify]` configures one or more `Notifier` adapters triggered by `egregore decision ask` (in addition to a one-line `hc send` notice to `egregore-demiurge` when live):

- `[notify.discord]`: sets `user_id` to DM the maintainer using `DISCORD_BOT_TOKEN`, read as [[Secrets]] describes. Without the token, the daemon warns at startup and sends nothing to Discord. On each daemon pass, `egregore daemon run` polls that DM channel read-only (`GET`) for replies matching a pending decision by reply reference, `#<id>` prefix, or sole pending decision, and routes them through `egregore decision answer`. A reply to an approval request that opens with "approve" or "refuse" is that verdict, with the rest of the reply as its note.
- `[notify.herdr]`: resolves `egregore-demiurge` via `hc get --json` and runs `herdr-app do agent.focus` (`action = "focus"`, default) or `herdr-app do terminal.peek` (`action = "peek"`).

Each notification follows the decision scheme in [[ask, decisions, and answer]], and approval requests list each file with its reason. The maintainer answers decisions in the [[Daemon interface]] rather than in the demiurge's chat. Notification failures are logged without failing `egregore decision ask`. Decisions are local to their specific issue and do not carry over across issues.

## See also

- [[ask, decisions, and answer]]
- [[Demiurge]]
- [[Daemon interface]]
- [[SQLite ledger]]
