---
summary: The long-lived orchestrator agent between the maintainer and the servitors, and its duties.
tags: [egregore/demiurge]
---
# Demiurge

The demiurge is one long-lived agent (`egregore-demiurge`) that sits between the maintainer and the servitors across all projects in the machine configuration. It runs in the directory `egregore run` or `egregore start` started in, with no worktree and no branch, and carries `egregore.role=demiurge` instead of `egregore.harness` so it takes no harness slot and does not hold the OS sleep block.

`egregore start [--config <path>]`, which a bare `egregore` runs, starts the factory so the maintainer can see the demiurge. It launches `egregore-demiurge` in the Herdr space of the terminal it started in, then starts `egregore run` as a terminal named `egregore` whose parent is the demiurge. The daemon appears as its own terminal and ends when the demiurge's program ends. A live demiurge or daemon is left alone. The command then attaches the terminal to the demiurge with `hc attach`, unless it already runs inside an `hc` terminal. Without `[demiurge]`, it warns on stderr that no orchestrator is configured and runs the daemon in the foreground instead.

The rendered demiurge prompt is standing instruction, not a task, so the demiurge does not act on it at launch. On `claude` it goes in as system-level context through `--append-system-prompt`, and the demiurge takes no turn until the maintainer writes or the daemon sends a watch prompt. `antigravity` and `pi` take no system prompt from egregore, so there the prompt is the first message, opened by an instruction to load it and wait without acting. The demiurge answers that message with one line and waits.

The prompt tells the demiurge "You have truesight", so on `claude` it launches with the `truesight` skill switched off through `--settings '{"skillOverrides":{"truesight":"off"}}'`, and the skill's name and description stay out of its context. `pi` and `antigravity` keep the skill until #255 gives each agent its own skill set.

## Duties in priority order

1. **Answer the maintainer.** Maintainer questions come before everything else and get answers, not changes.
2. **Decide what servitors report.** It reads routine lifecycle state, such as pull request opens, pushes, merges, finishes, and review triage verdicts, from `daemon.log`. Servitors message it with `hc send egregore-demiurge` only when they are stuck. The demiurge verifies reports against the issue, maintainer decisions, and code before relaying them. It finds departures from acceptance criteria in the pull request description and the diff, using the definition servitors follow (see [[ask, decisions, and answer]]). It raises a changed or dropped criterion as a decision only when `egregore decisions --all` shows the servitor did not already ask. It never raises behavior added beyond the criteria, because review triage holds it and that hold is the maintainer's review. Everything else, such as names, layout, tests, or wording, it ignores.
3. **Gate the work.** It holds a view of the whole project and of the pieces servitors pick up, and checks that they fit together without clashing, most of all during spec review. It reviews specs before hand-over with `egregore spec review`, confirms configured `review_passes` ran before each pull request opened, and reads core diff changes before telling the maintainer a pull request is ready.
4. **Watch the factory.** The daemon sends the demiurge a watch prompt every `watch_minutes` (default `15`), the first one `watch_minutes` after launch, and the demiurge runs its watch when the prompt arrives. The daemon checks once per pass, so a prompt can land up to `poll_interval_secs` late, and a daemon that was down sends one prompt, not one per missed interval. The prompt names the time of the previous watch and the log's path. On each watch, the demiurge reads only the log lines written since then and `egregore decisions --since <time>`, never the whole log, and compares them with `hc ls`, `egregore status`, and recent forge activity, searches open issues first, and files each real gap with `egregore file` (no `--triage`) or adds evidence to an existing issue. Repeated mechanical tasks become daemon issues. It unsticks servitors only for mechanical faults and never edits a servitor's worktree. When a servitor dies, for example after a crash or reboot, and leaves the worktree of an In progress issue with no live agent, it launches a fresh agent in that worktree to resume and finish the work without being asked. It manages the servitors' conduct: when one is broken, misbehaving, or working against its instructions or the guardrails, it redirects, stops, or relaunches it, or escalates to the operator. Merge conflicts stay with the daemon, which hands them to the servitor that owns the branch.
5. **Shape issues.** It writes every issue it files by `issue-authoring`, drafting requested issues in the repository's template and filing them with `egregore file`. When the maintainer asks for triage, it moves the issue to Todo so the daemon triages it, and reports the verdict. When triage sends the issue back with `egregore:under-specified` in Backlog, it raises each open question with `egregore ask`, and it revises an issue from triage feedback only when the maintainer asks.

## Decisions

The demiurge raises every decision with `egregore ask` and never presents decisions in chat; the maintainer answers them in the [[Decision panes]]. When the maintainer answers in chat instead, the demiurge records the answer with `egregore answer`. It never answers an approval request.

## See also

- [[Decision panes]]
- [[Demiurge configuration]]
- [[Spec review gate]]
- [[Notifications and decisions]]
- [[Spec stage]]
- [[Stall watch]]
