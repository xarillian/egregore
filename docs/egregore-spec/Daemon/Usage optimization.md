---
summary: Circuit breakers, schedule windows, routing tiers, dispatch gating, stall windows, and the shared build cache.
tags: [egregore/daemon]
---
# Usage optimization

- **Quota and rate-limit circuit breakers:** Track active slots, rate-limit errors, and cooldown deadlines per harness in SQLite. When one harness hits a cap, dispatch shifts eligible work to remaining harnesses instead of retrying the blocked harness.
- **Schedule windows:** Each harness in `~/.config/egregore/config.toml` has `daytime_slots` and `nighttime_slots`. `[schedule]` sets daytime from `daytime_start_hour` (default `8`) to `daytime_end_hour` (default `22`) in `America/Regina`, so the daemon can keep headroom during interactive work and drain queued work overnight. `max_concurrent` on a project caps its parallel runs. [[Harness slots]] says which agents hold the slots.
- **Complexity-tiered routing:** Routing rules map `(repo, issue_type, label)` to `(harness, model, effort)` so `Docs` and small `Enhancement` issues use lighter tiers while `Feature` and `Bug` work receive frontier capacity.
- **Dispatch gating:** Event-driven issue triage rejects under-specified issues before local dispatch. The red-branch pause stops dispatch to a repository while its default branch CI is failing. On GitHub, the daemon skips an issue unless the repository owner or issue triage (`github-actions[bot]`) last applied its `egregore:implementation`, and logs a `Skipped` line naming who did. The issue-label gate also removes such a label, but only once its workflow run starts. GitLab and Linear do not report who marked an issue ready, so the daemon dispatches their ready issues as before.
- **Stall windows:** Each harness has `stall_minutes` (default `30`, never `0`), the time its agents may go without the step their stage expects before the [[Stall watch|stall watch]] nudges them, and again after the nudge before it stops them. A stopped agent frees its slot and no longer holds the sleep inhibitor.
- **Shared build cache:** When `[worktree].shared_target_dir` is enabled, `egregore` sets `CARGO_TARGET_DIR` to a per-repository shared directory so new worktrees reuse compiled artifacts.

## See also

- [[Harness slots]]
- [[Daemon pass]]
- [[Stall watch]]
- [[Project manifest]]
