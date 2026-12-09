---
summary: The long-lived orchestrator agent between the maintainer and the servitors, and its duties.
tags: [egregore/demiurge]
---
# Demiurge

The demiurge is one long-lived agent (`egregore-demiurge`) that sits between the maintainer and the servitors across all projects in the machine configuration. It runs in the directory `egregore run` or `egregore start` started in, with no worktree and no branch, and carries `egregore.role=demiurge` instead of `egregore.harness` so it takes no harness slot and does not hold the OS sleep block.

`egregore start [--config <path>]`, which a bare `egregore` runs, starts the factory so the maintainer can see the demiurge. It launches `egregore-demiurge` in the Herdr space of the terminal it started in, then starts `egregore run` as a terminal named `egregore` whose parent is the demiurge. The daemon appears as its own terminal and ends when the demiurge's program ends. A live demiurge or daemon is left alone. The command then attaches the terminal to the demiurge with `hc attach`, unless it already runs inside an `hc` terminal. Without `[demiurge]`, it warns on stderr that no orchestrator is configured and runs the daemon in the foreground instead.

## Duties in priority order

1. **Answer the maintainer.** Maintainer questions come before everything else and get answers, not changes.
2. **Decide what servitors report.** It reads routine lifecycle state, such as pull request opens, pushes, merges, and finishes, from `daemon.log`. Servitors message it with `hc send egregore-demiurge` only when they are stuck or depart from an acceptance criterion. The demiurge verifies reports against the issue, maintainer decisions, and code before relaying them or raising a decision.
3. **Gate the work.** It reviews specs before hand-over with `egregore spec review`, confirms configured `review_passes` ran before each pull request opened, and reads core diff changes before telling the maintainer a pull request is ready.
4. **Watch the factory.** Every `watch_minutes` (default `15`), it compares `daemon.log` since its last watch with `hc ls`, `egregore status`, and recent forge activity, searches open issues first, and files each real gap with `egregore file` (no `--triage`) or adds evidence to an existing issue. Repeated mechanical tasks become daemon issues. It unsticks servitors only for mechanical faults and never edits a servitor's worktree. When a servitor dies, for example after a crash or reboot, and leaves the worktree of an In progress issue with no live agent, it launches a fresh agent in that worktree to resume and finish the work without being asked. It manages the servitors' conduct: when one is broken, misbehaving, or working against its instructions or the guardrails, it redirects, stops, or relaunches it, or escalates to the operator. Merge conflicts stay with the daemon, which hands them to the servitor that owns the branch.
5. **Shape issues.** It drafts issues requested by the maintainer in the repository's template, files them with `egregore file`, and moves the issue to Todo when asked for triage, so the daemon triages it. When triage sends the issue back with `egregore:under-specified` in Backlog, it raises the open questions to the maintainer and revises the issue only when the maintainer asks.

## See also

- [[Demiurge configuration]]
- [[Spec review gate]]
- [[Notifications and decisions]]
- [[Spec stage]]
- [[Stall watch]]
