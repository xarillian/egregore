---
summary: "The [demiurge] table, the demiurge role pool, and the model fallback chain."
tags: [egregore/demiurge]
---
# Demiurge configuration

When `[demiurge]` is set in `~/.config/egregore/config.toml`, each daemon pass launches `egregore-demiurge` if none is live.

## Demiurge role pool

The demiurge takes its harness and model from `role = "demiurge"` entries in `[[role_slots]]`, so every agent's harness and model live in one place. See [[Usage optimization]]. Its entries, in config order, are its fallback chain. Each pass skips an entry with no slots in the current window, and an entry whose `(harness, model)` is cooling down. A count above 1 adds nothing, because only one demiurge runs. An entry may set `mode`, and a blank `model` takes the harness's `default_model`.

Without `demiurge` entries, the chain is `antigravity` on `gemini-pro-orchestrator-neon`, then `claude` on `fable`, then `claude` on `opus`.

Only a real rate-limit or usage-allowance refusal cools a model down in `model_cooldowns` and falls back to the next candidate. A start timeout fails without cooling the model down.

```toml
[demiurge]                # turns the demiurge on
effort = "high"

[[role_slots]]
role = "demiurge"
harness = "claude"        # needs a [harnesses.claude] table
model = "fable"
daytime_slots = 1
nighttime_slots = 1
```

`[demiurge]` turns the demiurge on and holds `effort` and `watch_minutes`, the interval between the daemon's watch prompts to the demiurge (see [[Demiurge]]). It also holds two settings for the [[Daemon interface]]: `show`, the pane bare `egregore` focuses (`daemon` by default, or `demiurge`), and `interface_mode` (`auto` by default, `day`, or `night`). The review passes, the thorough priorities, and the spec review wait describe how a repository's work is reviewed, so each project's manifest sets them as `[review] passes`, `[review] thorough_priorities`, and `[spec] review_minutes`. See [[Project manifest]]. A `demiurge` entry that sets `effort` fails to load, and so do `demiurge` entries without a `[demiurge]` table.

Egregore no longer reads `[demiurge] harness` or `[demiurge.models]`, and a machine config that sets either fails to load. `egregore config migrate` turns them into `demiurge` entries. See [[config]].

The demiurge carries no `egregore.harness`, so it holds no [[Harness slots|harness slot]] and no sleep block, and the stall watch skips it. A `demiurge` entry on a harness with one slot, such as `pi` on a single Strata request slot, shares that slot uncounted with the agents that hold it.

```toml
[demiurge]
effort = "high"
watch_minutes = 15
show = "daemon"
interface_mode = "auto"
```

## See also

- [[Demiurge]]
- [[Spec review gate]]
- [[Project manifest]]
- [[config]]
