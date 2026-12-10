---
summary: "The [notify] adapters triggered by egregore ask and how conversational decisions are recorded."
tags: [egregore/demiurge]
---
# Notifications and decisions

`[notify]` configures one or more `Notifier` adapters triggered by `egregore ask` (in addition to a one-line `hc send` notice to `egregore-demiurge` when live):

- `[notify.discord]`: sets `user_id` to DM the maintainer using `DISCORD_BOT_TOKEN` (from env or system keyring `service="egregore"`, `key="DISCORD_BOT_TOKEN"`). On each daemon pass, `egregore run` polls that DM channel read-only (`GET`) for replies matching a pending decision by reply reference, `#<id>` prefix, or sole pending decision, and routes them through `egregore answer`. A reply to an approval request that opens with "approve" or "refuse" is that verdict, with the rest of the reply as its note.
- `[notify.herdr]`: resolves `egregore-demiurge` via `hc get --json` and runs `herdr-app do agent.focus` (`action = "focus"`, default) or `herdr-app do terminal.peek` (`action = "peek"`).

Each notification follows the decision scheme in [[ask, decisions, and answer]], and approval requests list each file with its reason. The maintainer answers decisions in the [[Decision panes]] rather than in the demiurge's chat. Notification failures are logged without failing `egregore ask`. Conversational decisions made outside `egregore ask` are recorded as delivered answers with `egregore decisions record <issue> --question ... --answer ...`.

## See also

- [[ask, decisions, and answer]]
- [[Demiurge]]
- [[Decision panes]]
- [[SQLite ledger]]
