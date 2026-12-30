---
summary: "The [aeon] table, the aeon role pool, and the model fallback chain."
tags: [egregore/aeon]
---
# Aeon configuration

When `[aeon]` is set in `~/.config/egregore/config.toml`, each daemon pass launches `egregore-aeon` if none is live.

## Aeon role pool

The aeon takes its harness and model from `role = "aeon"` entries in `[[role_slots]]`, so every agent's harness and model live in one place. See [[Usage optimization]]. Its entries, in config order, are its fallback chain. Each pass skips an entry with no slots in the current window, and an entry whose `(harness, model)` is cooling down. A count above 1 adds nothing, because only one aeon runs. An entry may set `mode`, and a blank `model` takes the harness's `default_model`.

Without `aeon` entries, the chain is `antigravity` on `gemini-pro-orchestrator-neon`, then `claude` on `fable`, then `claude` on `opus`.

The aeon compacts at the `context_limit` of its `aeon` entry, then of the entry's `[harnesses.<name>]` table, then 400,000. `[aeon]` has no `context_limit` key. See [[Harnesses#Context limit]].

Only a real rate-limit or usage-allowance refusal cools a model down in `swarm`'s in-memory state (`InMemorySwarmState`) and falls back to the next candidate. A start timeout fails without cooling the model down.

```toml
[aeon]                # turns the aeon on
effort = "high"

[[role_slots]]
role = "aeon"
harness = "claude"        # needs a [harnesses.claude] table
model = "fable"
daytime_slots = 1
nighttime_slots = 1
```

`[aeon]` turns the aeon on and holds `effort`, `watch_minutes`, and `instructions`. `watch_minutes` is the interval between the daemon's watch prompts to the aeon (see [[Aeon]]). `instructions` is text that egregore adds to the end of the prompt that starts the aeon, after the CLI reference. A running aeon reads a change at its next start. The table also holds two settings for the [[Daemon interface]]: `show`, the pane bare `egregore` focuses (`daemon` by default, or `aeon`), and `interface_mode` (`auto` by default, `day`, or `night`). A running daemon applies a changed `interface_mode` (see [[run#Machine config changes]]), while `show` matters only as bare `egregore` starts. The self-review steps and the thorough priorities describe how a repository's work is reviewed, so each project's manifest sets them as `[review.passes]` and `[review] thorough_priorities`. See [[Project manifest]]. An `aeon` entry that sets `effort` fails to load, and so do `aeon` entries without an `[aeon]` table.

Egregore no longer reads `[aeon] harness` or `[aeon.models]`, and a machine config that sets either fails to load. `egregore config migrate` turns them into `aeon` entries. See [[config]].

The aeon carries no `egregore.harness`, so it holds no [[Harness slots|harness slot]] and no sleep block, and the stall watch never nudges or stops it. Its terminal names its harness in `egregore.aeon-harness` instead, so an aeon that rests at its usage limit cools that harness down for every agent. See [[Stall watch#Agents paused at a usage limit]]. An `aeon` entry on a harness with one slot, such as `pi` on a single Strata request slot, shares that slot uncounted with the agents that hold it.

```toml
[aeon]
effort = "high"
watch_minutes = 15

[interface]
show = "daemon"
interface_mode = "auto"
```

## See also

- [[Aeon]]
- [[Spec review gate]]
- [[Project manifest]]
- [[config]]
