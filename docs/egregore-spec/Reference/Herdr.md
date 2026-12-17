---
summary: What Herdr, herdr-core, herdr-app, and hc are, how Egregore uses them, and where their documentation lives.
tags: [egregore/reference]
---
# Herdr

Herdr runs programs and coding agents in terminals that stay alive. Egregore launches every agent in a Herdr terminal and talks to it through Herdr, so the daemon never depends on a window being open.

## Parts

| Part | Role |
|---|---|
| `herdr-core` | Keeps terminals alive, even when the window closes. Its command-line client is `hc`. |
| `hc` | Starts, reads, waits on, and talks to terminals and agents. |
| `herdr-app` | The desktop window. It shows terminals and arranges them in **spaces** and **tabs**. It drives the window with `herdr-app do <command>` and lists it with `herdr-app ls`. |

A terminal has an address such as `t7`, or a name. A terminal also carries **labels**, key and value pairs that Egregore reads to tell its agents apart. See [[Agent terminals and Herdr]] for the labels and tab naming.

## What Egregore does with it

| Need | Command |
|---|---|
| Message an agent | `hc send <terminal> <text>`, which pastes the text and presses enter |
| Read a terminal's state, status message, and foreground command | `hc get <terminal>` (`--json` for machines) |
| List live terminals | `hc ls` |
| Read a resting agent's screen for a usage-limit notice | `hc read --json <terminal>` |
| End an agent and remove its terminal | `hc kill`, then `hc rm` |
| Put the maintainer's terminal on an agent | `hc attach` |
| Name an agent's tab | `herdr-app do tab.rename` |
| Focus or peek at the demiurge | `herdr-app do agent.focus`, `herdr-app do terminal.peek` |
| Show the demiurge beside the [[Daemon interface]] | `herdr-app do pane.focus`, then `terminal.keep` with `place: "right"` or `"down"` |
| Open, stack, and size the [[Decision panes]] | `herdr-app do pane.split`, `pane.rename`, `pane.swap`, `pane.resize` |
| Open a project's [[graph|dependency graph]] in a tab | `herdr-app do tab.new` with the `egregore-graph` mod |

`herdr-app` talks only to an open window and never opens one, so a launch never depends on the app. When the app is closed, the daemon names tabs on a later pass.

An agent's terminal state (`working`, `idle`, `done`, `error`) drives [[Harness slots]], [[Stall watch]], and the sleep inhibitor. The [[Demiurge]] and the daemon each run in a terminal of their own, started by `egregore`.

## Agents of your own

The same tools work in an interactive session, and a session started inside Herdr sees its own terminal id. Start a helper with `hc run --bg --name <name> --cwd <dir> <program> "<task>"`, wait for helpers with `hc wait --children all` instead of `sleep`, collect output with `hc read <name>`, and clean up with `hc kill <name>` and `hc rm <name>`.

## Documentation

- `hc --help`, and `hc <command> --help` for one command.
- `herdr-app --help`, `herdr-app commands` for every window command, and `herdr-app --skill` for the Agent Skill that explains driving the window and where `hc` fits.
- Settings: `~/.config/herdr-core/config.toml` for `hc`, and `~/.config/herdr-app` for the app (`HERDR_APP_HOME` picks another). Setting `notes = false` stops `hc` typing notes to parent agents.

## See also

- [[Agent terminals and Herdr]]
- [[Daemon pass]]
- [[Harness slots]]
- [[Stall watch]]
- [[Demiurge]]
- [[Harnesses]]
