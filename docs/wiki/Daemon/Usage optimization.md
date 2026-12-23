---
summary: Circuit breakers, schedule windows, role pools, dispatch gating, stall windows, and the shared build cache.
tags: [egregore/daemon]
---
# Usage optimization

- **Quota and rate-limit circuit breakers:** Track active slots, rate-limit errors, and cooldown deadlines per harness and model in `swarm` daemon RAM (`InMemorySwarmState`), served to `egregore status` over `swarm.sock`. When one harness hits a cap, dispatch shifts eligible work to remaining harnesses instead of retrying the blocked harness. When every harness with slots is cooling down, the daemon stops polling until one can start an agent. See [[Daemon pass#When no agent can start]].
- **Schedule windows:** Each harness in `~/.config/egregore/config.toml` has `daytime_slots` and `nighttime_slots`. `[schedule]` sets daytime from `daytime_start_hour` (default `8`) to `daytime_end_hour` (default `22`) in `America/Regina`, so the daemon can keep headroom during interactive work and drain queued work overnight. `max_concurrent` on a project caps its parallel runs. [[Harness slots]] says which agents hold the slots.
- **Role pools:** `[[role_slots]]` in the machine config gives each role (`spec`, `implementation`, `aeon`) its own slot pool. Each entry sets `role`, `harness` (which needs a `[harnesses.<name>]` table), an optional `model` and `effort` that fall back to the harness's `default_model` and `default_effort`, and `daytime_slots` and `nighttime_slots`. A role's entries, in config order, are its pool. The daemon takes the first entry that can run the work now: its harness and its `(harness, model)` are not cooling down, the entry has a free slot, and the harness is under its own limit, which stays a ceiling over every role. A rate-limited launch cools its whole harness, so the work falls through to the next entry on another harness. An aeon refusal cools only its `(harness, model)`, which also skips `spec` and `implementation` entries on that model. When no entry qualifies, the work waits for a later pass and the log names each skipped entry and why. Pools do not route by issue type or label, so every entry in a pool must handle any task of its role. A role with no entries draws from the harness pools: one entry per `[harnesses.<name>]` table in config order, with that harness's defaults and counts. The aeon is the exception: without entries, it runs its default chain. See [[Aeon configuration]]. `egregore diagnose` and config loading fail on an unknown role, an unlisted harness, a role with zero slots in both windows, two entries in one role with the same harness and model, and a leftover `[[routing]]` table, which role pools replaced. `egregore config migrate` comments the table out. See [[config]].

  ```toml
  [[role_slots]]
  role = "spec"
  harness = "claude"
  model = "fable"
  daytime_slots = 1
  nighttime_slots = 1

  [[role_slots]]
  role = "implementation"
  harness = "pi"            # model and effort come from the pi harness defaults
  daytime_slots = 1
  nighttime_slots = 2
  ```
- **Dispatch gating:** On GitHub, the daemon triages a Todo issue at pickup and dispatches it only when it passes, so under-specified issues never launch an agent. The red-branch pause stops dispatch to a repository while its default branch CI is failing. The daemon triages only an issue that the dispatch forecast would launch now, so an issue that waits for a slot costs no classifier call, and a failed triage moves the issue to Backlog so no later pass repeats it. GitLab and Linear keep their ready stages, and the daemon dispatches their ready issues as before.
- **Stall windows:** Each harness has `stall_minutes` (default `30`, never `0`), the time its agents may go without the step their stage expects before the [[Stall watch|stall watch]] nudges them, and again after the nudge before it stops them. A stopped agent frees its slot and no longer holds the sleep inhibitor.
- **Shared build cache:** When `[worktree].shared_target_dir` is enabled, `egregore` sets `CARGO_TARGET_DIR` to a per-repository shared directory so new worktrees reuse compiled artifacts.

## See also

- [[Harness slots]]
- [[Daemon pass]]
- [[Stall watch]]
- [[Project manifest]]
