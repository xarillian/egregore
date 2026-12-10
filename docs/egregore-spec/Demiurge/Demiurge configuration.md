---
summary: "The [demiurge] table, the demiurge role pool, and the model fallback chain."
tags: [egregore/demiurge]
---
# Demiurge configuration

When `[demiurge]` is set in `~/.config/egregore/config.toml`, each daemon pass launches `egregore-demiurge` if none is live. When `[demiurge].harness` is omitted, the fallback chain defaults to `antigravity` (`gemini-pro-orchestrator-neon`), then `claude` (`fable`, `opus`). When `harness` is set explicitly, `claude` defaults to `["fable", "opus"]`, `antigravity` defaults to `["gemini-pro-orchestrator-neon"]`, and `pi` or any other harness must declare `[demiurge.models.<harness>]` or `egregore diagnose` fails.

Model entries may be a model string or `{ model = "...", mode = "..." }`. Only a real rate-limit or usage-allowance refusal cools a model down in `model_cooldowns` and falls back to the next candidate. A start timeout fails without cooling the model down.

## Demiurge role pool

The demiurge can take its harness and model from `role = "demiurge"` entries in `[[role_slots]]` instead, so every agent's harness and model live in one place. See [[Usage optimization]]. Its entries, in config order, are its fallback chain. Each pass skips an entry with no slots in the current window, and an entry whose `(harness, model)` is cooling down. A count above 1 adds nothing, because only one demiurge runs. An entry may set `mode`, and a blank `model` takes the harness's `default_model`.

```toml
[demiurge]                # still turns the demiurge on
effort = "high"

[[role_slots]]
role = "demiurge"
harness = "claude"        # must be listed in [[harnesses]]
model = "fable"
daytime_slots = 1
nighttime_slots = 1
```

`[demiurge]` still turns the demiurge on and keeps `effort`, `review_passes`, `thorough_priorities`, `spec_review_minutes`, and `watch_minutes`, the interval between the daemon's watch prompts to the demiurge (see [[Demiurge]]). A `demiurge` entry that sets `effort` fails to load, and so do `demiurge` entries without a `[demiurge]` table. `demiurge` entries next to `[demiurge].harness` or `[demiurge.models]` fail to load too, since the two would disagree. Without `demiurge` entries, `[demiurge].harness` and `[demiurge.models]` work as above.

The demiurge carries no `egregore.harness`, so it holds no [[Harness slots|harness slot]] and no sleep block, and the stall watch skips it. A `demiurge` entry on a harness with one slot, such as `pi` on a single Strata request slot, shares that slot uncounted with the agents that hold it.

```toml
[demiurge]
effort = "high"
review_passes = ["/simplify", "/code-review medium"]
thorough_priorities = ["p0"]
spec_review_minutes = 15
watch_minutes = 15
```

## See also

- [[Demiurge]]
- [[Spec review gate]]
- [[Project manifest]]
