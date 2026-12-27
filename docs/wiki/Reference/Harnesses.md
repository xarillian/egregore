---
summary: The agent programs Egregore starts, what a harness config holds, and where each program's documentation lives.
tags: [egregore/reference]
---
# Harnesses

A harness is an agent program that Egregore starts in a [[Herdr]] terminal. The machine config (`~/.config/egregore/config.toml`) lists the harnesses a machine has. Egregore supports three:

| Harness | How Egregore gives it the issue heading | Notes |
|---|---|---|
| `claude` (Claude Code) | `--name` sets the session name | Egregore passes the routed model as `--model` and the effort as `--effort`, each only when set. Default model fallback for the [[Aeon]] is `fable`, then `opus`. The environment's `settings.json` holds the [[Secret guard]] hook |
| `antigravity` | A `title` command in `--settings` prints it | Default first choice for the aeon. The environment's `config/hooks.json` holds the [[Secret guard]] hook |
| `pi` | An extension loaded with `-e` takes `--egregore-heading` | Egregore writes the extension under its state directory. The environment holds the [[Secret guard]] extension, loaded the same way with `--egregore-bin`. Egregore passes the role pool entry's model as `--model` and the effort as `--thinking`. A model that a `[strata."<model>"]` table names runs on a local Strata server, which Egregore checks and starts before the launch: see [[Local coding model]] |

## What a harness config sets

- `daytime_slots` and `nighttime_slots`, the number of agents it may run across every role. This is a hard ceiling that describes what the harness or the machine can carry, such as one Strata request slot or a subscription's rate limit. See [[Usage optimization]] and [[Harness slots]].
- `default_model` and `default_effort`, which a role pool entry on the harness takes when it names no model or effort, and which every role uses when it has no `[[role_slots]]` entries.
- `stall_minutes`, how long an agent may go without the step its stage expects. See [[Stall watch]].
- `default_cooldown_minutes`, how long Egregore avoids a harness after a rate limit. See [[Daemon pass]].

Every harness starts with its own discovery of skills, commands, instruction files, MCP servers, and plugins turned off, pointed at an environment directory Egregore writes from the role's `[agents.<role>]` table and the baseline. The flags and variables each harness takes are in [[Agent environments]].

Which harness, model, and effort an agent runs on comes from its role's pool, not from the harness. See role pools in [[Harness slots]] and [[Usage optimization]].

A harness can also act as a decision model: `[classifier] backend = "harness"` runs a command several times and votes. See [[Project manifest]].

## Compaction

Every agent session that Egregore launches (spec, implementation, and aeon) compacts at 400,000 tokens. The maintainer set this limit on 2026-12-17. When a model's context window is smaller than 400,000 tokens, the session compacts at that model's own limit instead.

Each harness receives the 400,000-token limit through its own mechanism:

- `claude`: `--autocompact 400000` on every launch. Claude Code clamps values above the model's context window to that window.
- `antigravity`: `AGY_CLI_AUTO_COMPACT_OVERRIDE=400000` in the `env` prefix beside `ANTIGRAVITY_CONFIG_REL_DIR`. Antigravity clamps values above the active model's context window to that window.
- `pi`: `COMPACT_AT_TOKENS = 400_000` in `egregore-hooks.ts`. After each completed `turn_end`, the extension reads `ctx.getContextUsage()`. When `tokens` reaches 400,000, the extension calls `ctx.compact()`, which aborts the turn, and sends a continuation message once compaction finishes or fails. After a failure it tries again when the context has grown by another 40,000 tokens. An operator who cancels the compaction leaves the agent stopped. Models with a smaller context window trigger pi's built-in compaction at `contextWindow - reserveTokens` before the extension threshold is reached.

## Documentation

Each program documents itself. Egregore only starts it and sends it messages through `hc send`.

- Claude Code: <https://docs.claude.com/en/docs/claude-code>
- Antigravity: <https://antigravity.google/docs>
- pi: the program's own documentation.

## See also

- [[Agent environments]]
- [[Herdr]]
- [[Harness slots]]
- [[Local coding model]]
- [[Usage optimization]]
- [[Agent terminals and Herdr]]
- [[Secret guard]]
