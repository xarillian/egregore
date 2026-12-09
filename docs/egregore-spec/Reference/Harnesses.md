---
summary: The agent programs Egregore starts, what a harness config holds, and where each program's documentation lives.
tags: [egregore/reference]
---
# Harnesses

A harness is an agent program that Egregore starts in a [[Herdr]] terminal. The machine config (`~/.config/egregore/config.toml`) lists the harnesses a machine has. Egregore supports three:

| Harness | How Egregore gives it the issue heading | Notes |
|---|---|---|
| `claude` (Claude Code) | `--name` sets the session name | Egregore passes the routed model as `--model` and the effort as `--effort`, each only when set. Default model fallback for the [[Demiurge]] is `fable`, then `opus` |
| `antigravity` | A `title` command in `--settings` prints it | Default first choice for the demiurge |
| `pi` | An extension loaded with `-e` takes `--egregore-heading` | Egregore writes the extension under its state directory, and passes the routed model as `--model` and the effort as `--thinking`. A model that a `[[strata]]` entry names runs on a local Strata server, which Egregore checks and starts before the launch: see [[Local coding model]] |

## What a harness config sets

- `daytime_slots` and `nighttime_slots`, the number of agents it may run. See [[Usage optimization]] and [[Harness slots]].
- `stall_minutes`, how long an agent may go without the step its stage expects. See [[Stall watch]].
- Routing rules that map a repository, issue type, and label to a harness, model, and effort.
- `default_cooldown_minutes`, how long Egregore avoids a harness after a rate limit. See [[Daemon pass]].

A harness can also act as a decision model: `[classifier] backend = "harness"` runs a command several times and votes. See [[Project manifest]].

## Documentation

Each program documents itself. Egregore only starts it and sends it messages through `hc send`.

- Claude Code: <https://docs.claude.com/en/docs/claude-code>
- Antigravity: <https://antigravity.google/docs>
- pi: the program's own documentation.

## See also

- [[Herdr]]
- [[Harness slots]]
- [[Local coding model]]
- [[Usage optimization]]
- [[Agent terminals and Herdr]]
