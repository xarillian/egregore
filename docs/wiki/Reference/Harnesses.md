---
summary: The agent programs Egregore starts, what a harness config holds, and where each program's documentation lives.
tags: [egregore/reference]
---
# Harnesses

A harness is an agent program that Egregore starts in a [[Herdr]] terminal. The machine config (`~/.config/egregore/config.toml`) lists the harnesses a machine has. Egregore supports three:

| Harness | How Egregore gives it the issue heading | Notes |
|---|---|---|
| `claude` (Claude Code) | `--name` sets the session name | Egregore passes the routed model as `--model` and the effort as `--effort`, each only when set. Default model fallback for the [[Aeon]] is `fable`, then `opus`. The environment's `settings.json` holds the [[Secret guard]] hook |
| `antigravity` | A `title` command in `--settings` prints it | Default first choice for the aeon. The environment's `config/hooks.json` holds the [[Secret guard]] hook, and `--gemini_dir` makes agy read it (see [[Agent environments#How an Antigravity agent gets its hooks]]) |
| `pi` | An extension loaded with `-e` takes `--egregore-heading` | Egregore writes the extension under its state directory. The environment holds the [[Secret guard]] extension, loaded the same way with `--egregore-bin`. Egregore passes the role pool entry's model as `--model` and the effort as `--thinking`. A model that a `[strata."<model>"]` table names runs on a local Strata server, which Egregore checks and starts before the launch: see [[Local coding model]] |

## Resuming a session

After a [[Stall watch#Resuming the session|stall]], Egregore starts the harness again with the ID of the agent's session and an opening message. The session keeps its ID and its transcript.

| Harness | Flags |
|---|---|
| `claude` | `--resume <id> <message>` |
| `antigravity` | `--resume <id> --prompt-interactive <message>` |
| `pi` | `--session <id> <message>`. `--session-id` would start a new session for an unknown ID |

## What a harness config sets

- `daytime_slots` and `nighttime_slots`, the number of agents it may run across every role. This is a hard ceiling that describes what the harness or the machine can carry, such as one Strata request slot or a subscription's rate limit. See [[Usage optimization]] and [[Harness slots]].
- `default_model` and `default_effort`, which a role pool entry on the harness takes when it names no model or effort, and which every role uses when it has no `[[role_slots]]` entries.
- `stall_minutes`, how long an agent may go without the step its stage expects. See [[Stall watch]].
- `default_cooldown_minutes`, how long Egregore avoids a harness after a rate limit. See [[Daemon pass]].
- `context_limit`, the context tokens a session on it may hold. See [[#Context limit]].

Every harness starts with its own discovery of skills, commands, instruction files, MCP servers, and plugins turned off, pointed at an environment directory Egregore writes from the role's `[agents.<role>]` table and the baseline. The flags and variables each harness takes are in [[Agent environments]].

Which harness, model, and effort an agent runs on comes from its role's pool, not from the harness. See role pools in [[Harness slots]] and [[Usage optimization]].

A harness can also act as a decision model: `[classifier] backend = "harness"` runs a command several times and votes. See [[Project manifest]].

## Where usage limits come from

The [[Desktop window#Sidebar|sidebar]] shows how much of each harness's allowance is used. Each harness reports its limits in its own way:

| Harness | Source | When Egregore reads it |
|---|---|---|
| Claude Code in a terminal | `rate_limits` in the input of the status line command, which is `egregore hook claude-status-line` (see [[hook]]) | After each response. The first response of a session brings the first reading |
| Claude Code as an archon | `rate_limit_info.unifiedWindows` in the `rate_limit_event` of the event stream, because `claude -p` runs no status line command | At the end of each turn |
| Antigravity | `agy usage --json` | Every 5 minutes, while a role runs on Antigravity or it was used in the last 7 days |
| Codex | `account/rateLimits/read` on `codex app-server`, which answers without a turn. See [[Codex]] | Not read yet, because Egregore starts no agent on Codex. #642 adds the harness |
| pi | None found | Never. The sidebar shows pi's tokens and no limit |

- Claude Code reports a 5-hour, a weekly, and a spending limit. An archon's stream has only the first two. Only a Claude subscription or a gateway has limits, so an account that pays through an API key shows none.
- `unifiedWindows` is not in Claude Code's documentation. It was found in the output of version 2.1.358. If a release renames the field, archons stop reporting and terminals still report.
- Antigravity has a 5-hour and a weekly limit for `Gemini Models`, and both again for `Claude and GPT models` (version 1.6.5).
- The daemon keeps the last reading of each Claude Code limit, whichever agent sent it. An idle session sends its last reading again when its status line is drawn, so the daemon ignores a reading that repeats the same agent's last one. After a daemon restart, the first report of an idle session counts as new until another agent gets a response.
- Each reply of `agy` replaces all limits of Antigravity.
- A session that you open with `egregore archon attach` does not report its limits.
- The daemon keeps the limits in memory. After a restart, Claude Code has no reading until an agent gets a response.
- Any agent can report limits for Claude Code through its own socket. The daemon refuses a limit with a group of models, which Claude Code does not have. The limits change only what the sidebar shows, and no dispatch decision reads them.

The tokens come from the `requests` table of the [[Memory data model|memory log]], for every harness.

## Context limit

`context_limit` is the number of context tokens a session may hold. The default is 400,000 on every harness. Three keys set it, and the first one set wins:

1. `context_limit` on a `[[role_slots]]` entry, for that role on that entry.
2. `[archons.<name>] context_limit`, for that archon.
3. `[harnesses.<name>] context_limit`, for every agent on the harness.

```toml
[harnesses.claude]
daytime_slots = 2
nighttime_slots = 2
context_limit = 300000

[[role_slots]]
role = "implementation"
harness = "claude"
model = "claude-haiku-4-5"
daytime_slots = 1
nighttime_slots = 1
context_limit = 150000     # this model's window is 200,000
```

Egregore refuses a value you write that the harness or the model does not accept, and the error names the key, the accepted range, and the model. A `context_limit` on a harness table must be in the harness's range, and is checked against every model that takes it. The default of 400,000 is never refused.

| Harness | Accepted | When the model's context window is checked |
|---|---|---|
| `claude` | 100,000 to 1,000,000 | When the config loads. `claude-haiku-4-5` and `claude-opus-4-5` accept at most 200,000 |
| `antigravity` | 50,000 to 1,000,000 | Never. agy reports no window, and caps the value at the active model's window itself |
| `pi` | 50,000 to 1,000,000 | Before each pi launch, against the window pi reports for the model |

For a written limit, Egregore asks pi for its models with `pi --mode rpc`, and refuses the launch if pi does not list them within 30 seconds. When several providers list a bare model id, the largest window counts. A pi archon is checked against the window pi reports when it starts, before the first prompt, and a refused wake keeps the archon's session.

## Compaction

A spec, implementation, or aeon session compacts at its limit. When the model's context window is smaller, the session compacts at that model's own limit instead.

| Harness | Spec, implementation, and aeon | Archon |
|---|---|---|
| `claude` | `--autocompact <limit>` | `--autocompact 1000000` |
| `antigravity` | `AGY_CLI_AUTO_COMPACT_OVERRIDE=<limit>` in the `env` prefix | `AGY_CLI_AUTO_COMPACT_OVERRIDE=100%` |
| `pi` | `--egregore-compact-at <limit>` to `egregore-hooks.ts` | No flag |

Claude Code and Antigravity clamp a value above the active model's context window to that window. On pi, the extension reads `ctx.getContextUsage()` after each completed `turn_end`. When `tokens` reaches the limit, it calls `ctx.compact()`, skips the `stop` hook while compaction aborts the turn, and sends a continuation message once compaction finishes. pi's built-in compaction at `contextWindow - reserveTokens` still applies.

## Archon handoff

An archon starts a new session at its limit, so its harness is told to compact only at the model's context window. `egregore archon attach` passes the same setting when it resumes a configured archon on claude or agy.

After the turn in which the context reaches the handoff point, Egregore asks the archon for a handoff note and retires the session. The next wake starts a new session with the note. The handoff point is the limit, or 80% of the model's context window when that is lower. claude and pi report the window. agy does not, so its handoff point is the limit.

The highest usage any message of the turn reported counts, so a turn that the harness compacted still hands off. A session that gives no note is resumed on the next wake.

## Documentation

Each program documents itself. Egregore only starts it and sends it messages through `hc send`.

- Claude Code: <https://docs.claude.com/en/docs/claude-code>
- Antigravity: <https://antigravity.google/docs>
- pi: the program's own documentation.

## See also

- [[Agent environments]]
- [[Codex]]
- [[Herdr]]
- [[Harness slots]]
- [[Local coding model]]
- [[Usage optimization]]
- [[Agent terminals and Herdr]]
- [[Secret guard]]
