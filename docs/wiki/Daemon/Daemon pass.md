---
summary: What one pass reads and how effects apply once.
tags: [egregore/daemon]
---
# Daemon pass

Each pass reads central resource mirrors concurrently across projects into an immutable `WorldSnapshot`, computes typed `WorldDiff` transitions against the prior persisted mirror state, runs pure reconcilers over `WorldView`, and executes primitive idempotent effects:

- **Mirrors:** refresh live agent terminals, harness cooldowns, the model cooldowns of every role pool entry, and each project's default-branch CI, open staged issues, closed unreleased issues, open pull requests (head CI, `Review triage` status, labels, description, mergeability, and whether a review thread is unresolved), the default branch tip and which clean merge candidates are built on it (read only when a candidate could merge or a pull request conflicts), pull requests closed since the prior pass cursor (with their descriptions), branch checkouts, managed worktrees (reusing PR state already read for matching branches), new comments on the pull requests and issues checked out locally, the newest hundred failed runs of the `Egregore` workflow, the pull request under each open [[Stacked pull requests|stacked pull request]] the ledger recorded, and the `Review triage` status of each open pull request head whose ready agent may not have heard its verdict yet. See [[Comment hand-over]]. Loop mode runs with `ReadPolicy::BestEffort`, so a failing project slice logs its failure and remaining projects continue. `--once` runs with `ReadPolicy::Strict`, so a source read failure stops the pass and exits non-zero. Mirror cursors and observed watch snapshots live in daemon RAM (`InMemoryMirrorStore`), and advance per project only when that project finishes cleanly. Cooldowns and agent activity live in `swarm` daemon RAM (`InMemorySwarmState`).
- **Reconcilers:** pure functions returning idempotent `Intent` values without calling any forge, tracker, launcher, or SQLite store directly. The default reconcilers run in a fixed order, and that order is also the order free [[Harness slots|slots]] go in. See [[Daemon reconcilers]].
- **Executor:** applies primitive effects in order, updating an in-pass `PassOverlay` rather than mutating `WorldSnapshot`. Recorded effect keys in SQLite prevent duplicate execution for the same event, including after a daemon restart. A rate-limited launch records a harness cooldown for `default_cooldown_minutes` (default `30`) and re-evaluates only the active reconciler. An issue that triage sends back also re-evaluates the issue triage reconciler, which offers the freed slot to the next waiting issue. An agent first seen paused at its usage limit records a harness cooldown until the reset time its screen shows, or for `default_cooldown_minutes` when it shows none. When an effect call fails for one project, the executor logs the failure, skips that reconciler's remaining intents for that project, and leaves other projects and reconcilers running.
- **Failed triage runs:** after the observed-change lines, logs each failed `Egregore` workflow run on a tracked issue or open pull request that no earlier pass logged and no later verdict superseded, and records its run ID in `daemon_actions` so it is logged only once. A superseded run is recorded without a line. See [[Daemon log and console]].
- **Aeon watch:** after the aeon check, sends the live aeon a watch prompt once a `[aeon].watch_minutes` boundary after its launch has passed, and records it in `daemon_actions`. The daemon records each aeon launch there too, and counts an aeon it finds live with no launch record as launched when first seen. The operator bridge checks the board for new threads that wait on the operator every 60 seconds; see [[Divining bridges]]. See [[Aeon]].
After each pass, the daemon logs each ready issue left undispatched with why it waits (named open blockers, a red default branch, the project's `max_concurrent` cap, or no free slot in its role's pool, naming each skipped entry and why). It rebuilds each project's dependency graph, and logs a line only when a file changed (see [[graph]]). It holds a sleep inhibitor while agent runs are active and sends the morning digest when it is due. Between passes it waits `poll_interval_secs` (default `300`). While agents work or a harness cools down, the wait checks every poll step and starts the next pass early when a slot frees or a cooldown ends. An error in one check of the wait is logged as a line that names the check, such as `wait for next pass: list terminals failed: ...`, and the wait goes on with its next check. Before each pass in loop mode, it reads the machine config and each project's manifest again. See [[run#Machine config changes]] and [[run#Manifest changes]].

## See also

- [[run]]
- [[Daemon reconcilers]]
- [[Harness slots]]
- [[Daemon log and console]]
- [[Merge queue]]
- [[CI repair]]
- [[Comment hand-over]]
- [[Stacked pull requests]]
- [[Spec stage]]
- [[Stall watch]]
- [[Already-solved issues]]
- [[graph]]
