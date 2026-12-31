---
summary: The long-lived orchestrator agent between the operator and the servitors, and its duties.
tags: [egregore/aeon]
---
# Aeon

The aeon is the operator-facing orchestrator and head of the swarm (`egregore-aeon`), running as a built-in `resident` long-lived agent supervised by `crates/swarm/daemon` with its durable state and watch cursor stored in `egregore.db` (`archons` and `archon_schedules`). It works alongside any configured `[archons.<name>]` (domain-tending persistent agents) and supervises coding servitors across all projects in the machine configuration. It runs in the directory `egregore` or `egregore daemon run` started in, with no worktree and no branch, and carries `egregore.role=aeon` instead of `egregore.harness` so it takes no harness slot and does not hold the OS sleep block.

Bare `egregore [--config <path>] [--ledger <path>]` starts the factory workspace so the operator can see the aeon. It opens the [[Desktop window]], where the paused daemon draws the [[Daemon interface]]. The interface's `aeon` startup step launches `egregore-aeon` in a pane beside the interface, in the same tab, and then gives the interface the focus of that tab unless `[interface] show = "aeon"`. A window that bare `egregore` opened keeps [[Desktop window#Home page|Home]] in front of the tab. The daemon runs no pass until the operator presses Play in the window, presses `r` in the interface, or runs `egregore daemon run`. Until then it only [[Daemon pass#While polling is paused|observes its projects]]. While it is paused, it still keeps the aeon running and sends it watch prompts and board news. While it is stopped, it does neither. A live aeon is left alone. While a daemon is live, bare `egregore` starts nothing and focuses the daemon's pane. It exits non-zero naming the daemon's terminal when that pane is not in the window. Without the window or a desktop, bare `egregore` runs the interface in the Herdr terminal it started in. Outside Herdr, it then starts itself in a Herdr terminal named `egregore` and attaches to it with `hc attach`. Without `[aeon]`, bare `egregore` refuses to start and exits non-zero, telling the operator to add `[aeon]` or run `egregore daemon run`.

The rendered aeon prompt combines the generic orchestrator base in `crates/swarm/daemon/src/prompts/aeon_base.md`, the factory controller section in `crates/factory/workflows/src/prompts/aeon_factory.md`, the output of `egregore --help`, and the operator's `[aeon] instructions`. It is standing instruction, not a task, so the aeon does not act on it at launch. Every harness loads the rendered prompt as system context with no opening user message, and the aeon takes no turn until the operator writes or the daemon sends a watch prompt:

- `claude` receives the prompt through `--append-system-prompt`.
- `pi` receives the prompt in the environment's `context.md`, loaded through `--append-system-prompt <env>/context.md`.
- `antigravity` receives the prompt in the environment's `AGENTS.md`, loaded through `--gemini_dir <env>`.

The prompt tells the aeon "You have truesight", so the `truesight` skill should stay out of its context, where it would read as a cue to load the skill. `[agents.aeon]` decides its skills on every harness, as [[Agent environments]] describes. Leave `truesight` out of that list.

## Duties in priority order

1. **Answer the operator.** Operator questions come before everything else and get answers, not changes.
2. **Answer servitors and check their work.** Servitors have no `hc` and report no progress. The daemon records pull request opens, pushes, merges, finishes, and review triage verdicts, and the aeon reads them with `egregore state` (see [[state]]). A servitor that cannot go on asks with `egregore divine ask`. The aeon reads the issue and the code, then answers or puts the question before the operator, by the rule in [[divine#Questions]]. It finds departures from acceptance criteria in the pull request description and the diff. It posts a changed or dropped criterion with `egregore divine post` only when `egregore divine list --all` shows no question about it. It never raises behavior added beyond the criteria, because review triage holds it and that hold is the maintainer's review. Everything else, such as names, layout, tests, or wording, it ignores.
3. **Gate the work.** It holds a view of the whole project and of the pieces servitors pick up, and checks that they fit together without clashing, most of all during spec review. It checks that each spec fits the design of its own project and covers what the issue's purpose needs, then approves, revises, or denies it with `egregore spec review`, or sends it to the operator. With `[spec] approval = "both"`, the operator then approves each spec that the aeon approved, and with `"operator"` the aeon reviews none. [[Spec review gate]] states the standard. It confirms that the servitor did the `[review.passes]` steps of its harness before each pull request opened, unless `[review] self` is off, and reads core diff changes before telling the operator a pull request is ready.
4. **Watch the factory.** The daemon sends the aeon a watch prompt every `watch_minutes` (default `15`), the first one `watch_minutes` after launch, and the aeon runs its watch when the prompt arrives. The daemon checks once per pass, and every 30 seconds while it is paused, so a prompt can land up to `poll_interval_secs` late, and a daemon that was down sends one prompt, not one per missed interval. On each watch, the aeon reads what changed since its last watch with `egregore state --new` and the open threads and questions with `egregore divine list`. It compares them with `hc ls`, `egregore status`, and recent tracker and git forge activity, searches open issues first, and files each real gap with `egregore issue create` (no `--triage`) or adds evidence to an existing issue. Repeated mechanical tasks become daemon issues. It unsticks servitors only for mechanical faults and never edits a servitor's worktree. When a servitor errors (`AgentErrored`) or dies, for example after a crash or reboot, and leaves an in-progress worktree without a live agent, the aeon inspects the terminal, closes it if errored, relaunches a fresh agent in that worktree to finish the work without being asked, and reports what it did. It leaves an agent with an open row in `stalls` alone, because the daemon follows that one up ([[Stall watch#After a stop]]). It manages the servitors' conduct: when one is broken, misbehaving, or working against its instructions or the guardrails, it redirects, stops, or relaunches it, or escalates to the operator. Merge conflicts stay with the daemon, which hands them to the servitor that owns the branch.
5. **Shape issues.** It writes every issue it files by `issue-authoring`, drafting requested issues in the repository's template and filing them with `egregore issue create`. When the operator asks for triage, it moves the issue to Todo so the daemon triages it, and reports the verdict. When triage sends the issue back with `egregore:under-specified` in Backlog, it posts each open question that needs the operator with `egregore divine post --question`, and it revises an issue from triage feedback only when the operator asks.

## Board threads

Polls and approvals are local to their specific issue and do not carry over across issues. The aeon posts decisions with `egregore divine post` and never presents pending board items in chat. The operator resolves them in `Panel::Board` inside the [[Daemon interface]]. When the operator answers a pending poll in chat instead, the aeon records the verdict with `egregore divine verdict`. It cannot record a verdict on a spec or a file request, so it points the operator at the thread. It never resolves a poll, an approval, or a spec it sent to the operator on its own, and it never records routine conversational choices on the board.

The daemon types each servitor question, and each reply and verdict on the aeon's threads, and each reply in which the operator [[Divining bridges#Mentions|mentions]] `@aeon`, into the aeon's session, ending with the `egregore divine reply` command for it. The aeon answers on the thread, because a discussion on the board stays on the board. In its session, it may point the operator at one thread by ID and say why that thread needs them. It never reports how many board items are waiting, because the interface already shows that count.

## Guardrails

The aeon never restarts, kills, removes, or replaces its own session unless the operator explicitly asks for that exact restart. If a change requires a new session, it tells the operator and waits. It never approves pull requests, merges or pushes to factory branches, edits servitor worktrees, or sends unapproved external messages.

## See also

- [[Daemon interface]]
- [[Aeon configuration]]
- [[Archons]]
- [[Spec review gate]]
- [[Divining bridges]]
- [[divining]]
- [[divine]]
- [[state]]
- [[Spec stage]]
- [[Stall watch]]
