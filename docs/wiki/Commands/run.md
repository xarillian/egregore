---
summary: Plays, pauses, stops, and quits the dispatch and cleanup daemon, ends a harness's cooldown, prints the log, and decides which projects it polls.
tags: [egregore/commands]
---
# daemon run, pause, stop, resume, end-cooldown, quit, and log

Usage:
- `egregore daemon run [--once] [--paused] [--foreground] [--all] [--interval-secs <N>] [--config <path>] [--ledger <path>]`
- `egregore daemon pause [--ledger <path>]`
- `egregore daemon stop [--ledger <path>]`
- `egregore daemon resume <agent> [--ledger <path>]`
- `egregore daemon end-cooldown <harness>`
- `egregore daemon quit`
- `egregore daemon log [--limit <N>] [--follow]`

Local dispatch and cleanup daemon. The machine config (`~/.config/egregore/config.toml`, or `--config`) supplies harnesses, role pools, schedule, and decision models wherever the daemon starts.

## Play, Pause, and Stop

The operator sets one of three states, which the ledger keeps across restarts:

| State | Set by | What the daemon does |
|---|---|---|
| Play (`Polling`) | `egregore daemon run`, `r` in the [[Daemon interface]], or **Play** in the [[Desktop window]] | Works. It tells each agent that was asked to stop to continue. |
| Pause (`Paused`) | `egregore daemon pause`, `p` in the interface, or **Pause** in the window | Starts no servitor, merges nothing, repairs no CI, and sends servitors no message. Running agents finish their work. The aeon and the [[Archons#Pause and Stop|archons]] still get their mail, schedules, and alarms. |
| Stop (`Stopped`) | `egregore daemon stop`, or **Stop** in the window | Does everything Pause does, sends the aeon and the archons nothing, and asks each working servitor to finish its step and end its turn. |

While paused or stopped, the daemon still [[Daemon pass#While polling is paused|observes its projects]]. A running daemon reads the state before each step of a pass and applies nothing more once it leaves Play, except the claim of an issue whose agent already runs. An issue triage verdict that arrives after that is dropped before the tracker, the ledger, or the daemon log hears it. The decision model's cost is spent, and the next pass in Play judges the issue again.

Pause after Stop leaves stopped agents stopped. Only Play or `egregore daemon resume` continues them.

### Play, Pause, and Stop from the window

The operator can undo a change from the window for `undo_secs` ([[Machine config]]). The command line and the terminal interface apply every change at once, and offer no undo.

- **Pause and Stop** apply at once. Undo puts the state before them back in force. After a Stop from Pause, undo also tells the agents that this Stop asked to continue. Agents asked earlier stay stopped.
- **Play** waits until the undo time ends, and undo drops it.

The daemon holds one change, in memory (`crates/swarm/server/src/polling.rs`). A new change replaces it, and a change from the command line or the terminal interface drops it. A daemon that ends drops a Play that waits.

## How Stop asks agents to stop

Stop is a request, not a kill. The daemon sends each working servitor one message that asks it to finish the step it is on, start nothing new, and end its turn. The agent keeps its terminal, its session, and its worktree. `egregore status` shows it as `stopping` while it is mid-turn and as `stopped` once it rests.

- The daemon repeats the sweep every 30 seconds while stopped, so it also asks an agent that a pass launched as Stop landed, one whose terminal refused the message, and one that woke by itself. It asks each agent once per Stop.
- A resting servitor has no step to finish, so it gets no message.
- The aeon gets no request. It stays open for the operator, and the daemon sends it nothing.
- Archons get no request. A working archon finishes its turn, and the daemon wakes none until Play.
- A pause of one issue sends the same request to the agents of that issue ([[Issue control]]). Play does not continue them, and Resume on the issue does.
- A servitor that was asked to stop ends its turn without the [[hook|stop hook]]'s checks.
- The [[Stall watch]] neither nudges nor stops an agent that was asked to stop.

On Play, each agent that was asked to stop hears that it can continue, in the terminal it already has. These agents take free [[Harness slots|slots]] before any other work does. An agent without a free slot stays stopped until one opens.

`egregore daemon resume <agent>` tells one agent to continue, in any state and without taking a slot. `<agent>` is the terminal address or name that `egregore status` shows. The daemon does not ask that agent again until the next Stop.

Without a running daemon, `egregore daemon stop` records the state and sends the messages itself through `hc`, and `egregore daemon resume` does the same. Because no daemon answers, a servitor's stop hook still runs its checks.

## Ending a cooldown

A harness that reached its usage limit cools down until the limit resets (see [[Stall watch#Agents paused at a usage limit]]). When the limit is gone earlier, for example because you reset your usage, run `egregore daemon end-cooldown <harness>`. `<harness>` is the name of its `[harnesses.<name>]` table.

The command ends the cooldown of the harness and of every model on it. A pass then starts at once, launches agents on the harness, and sends the messages that the daemon held. A paused or stopped daemon does this only once it plays again. Mail from an archon turn that hit the limit still waits for the turn's retry backoff.

The daemon log gets one line, `<harness> cooldown: ended (by the operator)`. The command prints one of these lines and exits 0:

| Situation | Output |
|---|---|
| The harness or a model on it was cooling down | ``Ended the cooldown of `claude`. The daemon's next pass can start agents on it.`` |
| Neither was cooling down | `` `claude` is not cooling down, so nothing changed.`` |
| No daemon runs, so there are no cooldowns | `No daemon is running, so no harness is cooling down.` |

A limit notice from before the end does not start the cooldown again, also after a daemon restart. A new limit does. The command does not wake the agents that stopped at the limit.

## Quitting and reading the log

`egregore daemon quit` asks the daemon serving `swarm.sock` to end its process, as `q` in the [[Daemon interface]] does. The daemon finishes the step in progress first. Closing the [[Desktop window]] that the daemon runs in quits it the same way. Without a running daemon, the command says so and exits 0. Agents the daemon launched, the aeon included, keep running.

`egregore daemon log` prints the running daemon's latest log records, 50 by default, one per line as `<timestamp> <verb> <sentences>`. `--follow` keeps printing new records until the daemon stops. Without a running daemon, the command exits 1.

## Standby and polling lifecycle

Bare `egregore` runs the daemon in a terminal of the [[Desktop window]] behind the [[Daemon interface]], in standby. It sets `DaemonPollingState::Paused` in the ledger, unless the state is `Stopped`, which it keeps. `egregore daemon run --paused` does the same. In standby, the daemon runs no pass and launches no servitor. It keeps the aeon running and wakes the [[Archons#Pause and Stop|archons]], unless the state is `Stopped`. It still observes its projects at startup and then at the poll interval. An observation records the agents, pull requests, and label changes it reads, and changes nothing on a forge, a tracker, or an agent. See [[Daemon pass#While polling is paused]].

- Running `egregore daemon run` when a live `egregore` terminal exists in Herdr (unless `--foreground` is set) sets `DaemonPollingState::Polling` in the ledger and exits 0. The standby daemon begins polling on its next standby check. A daemon that is already polling runs a pass at once, also while it [[Daemon pass#When no agent can start|waits for a usage limit to reset]].
- Running `egregore daemon run` without a live `egregore` terminal (or with `--foreground`) sets `DaemonPollingState::Polling` and runs the polling loop in the current terminal.
- Running `egregore daemon run --once` executes one strict pass in the foreground and exits without changing the state. While paused or stopped, the pass applies nothing. While paused, it still launches the aeon and wakes the archons that are due. While stopped, it launches and wakes none, and asks working servitors to stop.

## Project scope

The directory the daemon starts in decides which projects it polls:

- **Inside a project checkout**, the daemon polls that repository alone. A directory is inside a project when the root of its git checkout holds `.agents/egregore.toml`, and a worktree of the project counts. The project's settings come from the main checkout's `.agents/egregore.toml`, so a worktree's edits to its own manifest do not change the run. The slug and path come from the `[projects."<owner>/<repo>"]` table whose `path` is the main checkout, or else from the checkout's `origin` remote. A remote that names no `owner/repo` is an error that names the remote.
- **Outside any project, or with `--all`**, the daemon polls every `[projects."<owner>/<repo>"]` table in the machine config.

Nothing stops a daemon started inside a project from running beside an `--all` daemon, and then both poll that project.

## Strata servers

The daemon stops the Strata servers that Egregore started once no agent uses them (see [[Strata launch check]]). At startup, and as a `--once` run exits, it stops only a server that no agent has used for the entry's `idle_stop_minutes`, so a `--once` run leaves alone the servers that a looping daemon beside it holds. A looping daemon checks every minute for servers that have gone unused that long. As it exits on SIGINT, SIGTERM, or SIGHUP, it stops every server no agent uses at once. More SIGTERM and SIGHUP signals do not cut that shutdown short, and a second SIGINT ends the daemon at once with status 1.

Startup refuses to run while any project it would poll has no `[pickup]` section, and the error lists every such project with its manifest path (see [[Pickup filter]]). Bare `egregore` runs the same check before it launches the aeon or the standby daemon. Startup then validates the machine config, project manifests, SQLite ledger, and daemon log before entering the loop. A project whose forge or tracker token is missing does not stop the start. It waits, and the daemon warns and polls the others ([[Secrets#What the daemon reads]]). Once in loop mode, pass, sleep inhibitor, wait, and log errors do not stop the daemon. On a global pass error, the daemon logs the failure (writing to stderr if the log itself fails), reconciles the sleep inhibitor against live terminals when `hc` responds or leaves it unchanged when `hc` fails, and waits for the next pass. An error in one check of the wait between passes is logged with the name of the check, and the wait goes on, so a slot that frees afterwards still starts the next pass early (see [[Daemon pass]]). With `--once`, any pass, sleep inhibitor, or log error exits non-zero. An archon that cannot be woken or settled is a line in the log.

## Manifest changes

A looping daemon reads each project's manifest again before every pass. When a setting changed, the daemon rebuilds the project's tracker and forge from the new manifest and logs `Reloaded the manifest of <repo> from <path>.` The next pass runs by it, so a change to `[pickup]`, `[review]`, or any other manifest key takes effect without a restart, and the daemon dispatches the issues that `egregore status` lists. An edit that changes no setting, such as a comment, logs nothing. A changed file is applied once two reads 100 ms apart agree, so the daemon does not act on a half-saved one. If the new config turns on a feature whose secret is missing, the daemon also logs a warning that names the secret. Agents that are already running keep what they launched with.

A manifest that does not parse, has no `[pickup]` section, lacks a required Linear `maintainer`, or names a tracker or forge the daemon cannot connect to leaves the project on the last valid manifest. The daemon logs `Kept the last valid manifest of <repo>, because <path> is not valid: <error>` once. It logs the line again only when the error changes, or when the manifest breaks again after it was valid. `egregore status` reads the manifest itself, so it reports the error instead of the queue. An edit that moves a running project to a forge or tracker whose key is missing or locked also keeps the last valid manifest. The logged error says how to add or unlock the key (see [[Secrets#The Keys page]]).

`--once` reads each manifest once.

## Machine config changes

A looping daemon reads the machine config and the [[Archons|archon]] files again before every pass, ahead of the manifests. When a setting changed, the daemon rebuilds what depends on it, such as credentials, sandbox settings, and the project list. It logs `Reloaded the machine config from <path>.`, and the pass that follows runs by the new config. This covers every key except `[interface] show`, which only picks the pane that bare `egregore` focuses as it starts. An edit that changes no setting, such as a comment, logs nothing. A changed file is applied once two reads 100 ms apart agree, so the daemon does not act on a half-saved one. If the new config turns on a feature whose secret is missing, the daemon also logs a warning that names the secret. A paused or stopped daemon runs no passes, so it applies the change before its first pass after it resumes. Until then, its observations and its archons use the machine config and manifests from before the pause. `--interval-secs` still wins over `poll_interval_secs`.

A change applies as a whole or not at all. The daemon keeps the last valid config when the file does not parse, or when it names something that the daemon cannot use, such as a new project without `[pickup]` or an App key that it cannot read. It then logs `Kept the last valid machine config, because <path> cannot be applied: <error>` once. It logs the line again only when the error changes, or when the file breaks again after it was valid. The daemon tries again before each pass, so a problem outside the file, such as a missing key file, needs no second edit. An edit that adds a project whose key is missing or locked is applied. The project waits, the daemon logs a warning, and it connects the project once the key arrives (see [[Secrets#What the daemon reads]]).

The daemon also reads `secrets.env` again before every pass. A changed key takes effect as a change of the config does, and the daemon logs `Reloaded the keys.` A change in the window starts a pass at once.

The archon files beside the machine config are part of it, so one that does not load keeps the whole last valid machine config. The files of each project stand alone. A change to them logs one of these lines:

- `Reloaded the archons of <repo> from <folder>.`
- `Kept the last valid archons of <repo>, because <error>`. The other projects and the machine config still change.
- `Stopped the archons of <repo>, because <error>`. The files do not load, and the machine config no longer allows the last valid archons, for example because an approval is gone.
- `Started no archon of <repo>, because <error>`. The files do not load, and the daemon never read a valid set, for example because the same change added the project.

At startup, an archon file that does not load stops the daemon, whichever place it is in.

Changes affect agents that are already running as follows:

- **Model, harness, and environment:** agents keep what they launched with.
- **Archons:** an archon that is not defined any more is retired, and an edited one changes at its next wake. See [[Archons#Adding, changing, and removing an archon]].
- **Sleep:** after a change to `keep_awake`, the next pass replaces or releases the sleep inhibitor. See [[Machine config]].
- **Fewer slots:** a harness with more running agents than slots launches nothing new, and its agents keep running. An idle agent gets no messages until a slot is free, so on a harness with zero slots its messages wait. An agent whose `[harnesses.<name>]` table is gone needs no slot and still gets its messages.
- **Credentials:** agents ask the daemon for a credential on each call, so they act as the new identity after `identity` or `[github_app]` changes. See [[Secrets#The credential socket]].
- **Removed projects:** agents keep running and still count against their harness's slots. The daemon does nothing more for the project, which includes hand-overs, the stall watch, and worktree cleanup.

A daemon started inside a project checkout keeps polling that project alone, whatever `[projects]` lists. `--once` reads the machine config once.

A new egregore build still needs a restart, and `egregore status` says when the daemon runs an older build than the one on disk (see [[status]]).

## See also

- [[Pickup filter]]
- [[Daemon pass]]
- [[Daemon log and console]]
- [[status]]
- [[Usage optimization]]
- [[Harness slots]]
