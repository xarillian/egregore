---
summary: The long-lived orchestrator agent between the maintainer and the servitors, and its duties.
tags: [egregore/demiurge]
---
# Demiurge

The demiurge is one long-lived agent (`egregore-demiurge`) that sits between the maintainer and the servitors across all projects in the machine configuration. It runs in the directory `egregore run` or `egregore start` started in, with no worktree and no branch, and carries `egregore.role=demiurge` instead of `egregore.harness` so it takes no harness slot and does not hold the OS sleep block.

`egregore start [--config <path>]`, which a bare `egregore` runs, starts the factory so the maintainer can see the demiurge. It launches `egregore-demiurge` in the Herdr space of the terminal it started in, then starts `egregore run` as a terminal named `egregore` whose parent is the demiurge. The daemon appears as its own terminal and ends when the demiurge's program ends. A live demiurge or daemon is left alone. The command then attaches the terminal to the demiurge with `hc attach`, unless it already runs inside an `hc` terminal. Without `[demiurge]`, it warns on stderr that no orchestrator is configured and runs the daemon in the foreground instead.

## Duties in priority order

1. **Answer the maintainer.** Maintainer questions come before everything else and get answers, not changes.
2. **Decide what servitors report.** It reads routine lifecycle state, such as pull request opens, pushes, merges, finishes, and review triage verdicts, from `daemon.log`. Servitors message it with `hc send egregore-demiurge` only when they are stuck. The demiurge verifies reports against the issue, maintainer decisions, and code before relaying them. It finds departures from acceptance criteria in the pull request description and the diff, using the definition servitors follow (see [[ask, decisions, and answer]]). It raises a changed or dropped criterion as a decision only when `egregore decisions --all` shows the servitor did not already ask. It never raises behavior added beyond the criteria, because review triage holds it and that hold is the maintainer's review. Everything else, such as names, layout, tests, or wording, it ignores.
3. **Gate the work.** It reviews specs before hand-over with `egregore spec review`, confirms configured `review_passes` ran before each pull request opened, and reads core diff changes before telling the maintainer a pull request is ready.
4. **Watch the factory.** Every `watch_minutes` (default `15`), it compares `daemon.log` since its last watch with `hc ls`, `egregore status`, and recent forge activity, searches open issues first, and files each real gap with `egregore file` (no `--triage`) or adds evidence to an existing issue. Repeated mechanical tasks become daemon issues. It unsticks servitors only for mechanical faults and never edits a servitor's worktree. When a servitor dies, for example after a crash or reboot, and leaves the worktree of an In progress issue with no live agent, it launches a fresh agent in that worktree to resume and finish the work without being asked. It manages the servitors' conduct: when one is broken, misbehaving, or working against its instructions or the guardrails, it redirects, stops, or relaunches it, or escalates to the operator. Merge conflicts stay with the daemon, which hands them to the servitor that owns the branch.
5. **Shape issues.** It writes every issue it files by `issue-authoring`, drafting requested issues in the repository's template and filing them with `egregore file`. When the maintainer asks for triage, it moves the issue to Todo so the daemon triages it, and reports the verdict. When triage sends the issue back with `egregore:under-specified` in Backlog, it raises the open questions to the maintainer, and it revises an issue from triage feedback only when the maintainer asks.

## See also

- [[Demiurge configuration]]
- [[Spec review gate]]
- [[Notifications and decisions]]
- [[Spec stage]]
- [[Stall watch]]
