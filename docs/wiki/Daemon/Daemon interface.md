---
summary: The full-screen terminal interface drawn with ratatui, with swappable log, board, and dependency graph panels over Cap'n Proto RPC.
tags: [egregore/daemon]
---
# Daemon interface

Bare `egregore` runs the paused daemon in a terminal of the [[Desktop window]], or in a Herdr terminal without one, and labels that terminal `egregore.role=daemon` until it stops. The `aeon` startup step launches `egregore-aeon` beside the interface in the same tab (right of a pane at least twice as many columns wide as it is rows tall, and below any other). An aeon restarted later takes the same place. The `egregore-interface` crate draws the interface with ratatui using the palette and Kitty graphics helpers from `crates/foundation/style`.

## Startup

From its first frame, the interface shows the Bauhaus composition and `[egregore: initializing]`. Each startup step prints one line while it runs and updates that line when it finishes:

1. `config` reads the machine config. The manifests of the projects to poll load after this step, so a broken manifest stops the start before any question about secrets.
2. `secrets` opens `keys.sock`, on which the window answers for a password manager, and reads the entries of `secrets.env` that those projects and the enabled features need. When a password manager has to be unlocked and the daemon runs in the [[Desktop window]], the window asks. Otherwise the interface hands the terminal back and asks first, and Enter skips the password manager. See [[Secrets#What the daemon reads]].
3. `projects` connects each project to poll and names them.
4. `socket` opens the credential socket (`broker.sock`).
5. `ledger` opens `egregore.db`, initializes the in-memory `swarm` state and mirror store, and starts `DaemonRpcHost` serving `divining.sock`, `swarm.sock`, and `factory.sock`. See [[Capabilities and IPC]].
6. `strata` stops idle Strata servers started by egregore that no agent has used for `idle_stop_minutes`.
7. `aeon` launches `egregore-aeon` beside the interface (after `strata`, since a local-model aeon needs its server).
8. `daemon` starts the loop, paused.

Each startup warning prints on its own line. After startup, the steps move into the log and the slot widget says whether an aeon is watching. It never shows the aeon's Herdr terminal address.

## Layout

The composition is a diagonal: the `egregore` wordmark along a Bauhaus Black bar, a Bauhaus Red rule above it, and Bauhaus Blue and Bauhaus Yellow bands below it.

The main panel switches between three views (defaulting to `Panel::Log`):

- `Panel::Log`: the home view, with the queue the last pass left above the daemon log stream subscribed from `swarm`'s `LogStream::subscribe`. The status line shows when the last pass ended and when the next one starts.
- `Panel::Board` (`m`): `divining` ranked feed, thread expansion, nested replies, reactions, and inline verdicts on `file_request`, `spec_draft`, and `poll` attachments via `FeedViewer`. Each thread takes two rows: its urgency, title, and age, then `unread` when it has activity since the operator last read it, its board, author, replies, open attachments, and tags. An open thread shows its replies with each author and age, the operator in Bauhaus Blue. It opens at its newest reply and scrolls back to its title. It reloads within the feed's two seconds when the feed shows newer activity on it, so a conversation stays live without reopening it. A reply being written sits under a "reply" rule, wraps upward between words, up to six rows, and pushes the thread up above it so the whole conversation stays in view. The arrow keys, Home, and End move its cursor, up and down by wrapped row, and Delete removes the character under it. After a reply, the thread shows its newest replies and the bottom line says `reply sent` for three seconds before the key hints return. An error stays until the next key. The operator reads a thread by opening it, replying to it, or recording a verdict on it, from the interface or the CLI.
- `Panel::Graph` (`g`): interactive ANSI box-drawing dependency graph rendered from `factory`'s `GraphViewer` snapshots. See [[graph]].

A swappable widget slot replaces the legacy three-column queue. By default, it renders a clickable `board` chip in Bauhaus Red with the number of unread threads, the `working` and `waiting` agent counts from `SwarmObserver::snapshot`, and whether an aeon is watching. Key hints reserve `HINTS_WIDTH = 55` columns so hints never wrap. In small panes, the interface falls back to a compact layout without the composition. The config view (`c`) drops the composition as well.

## Usage limits

The log view shows reached usage limits above the log, where they stay while the log scrolls, while polling is paused, and in the compact layout:

- `no agents can start until 22:20`, on a row of its own, when every harness that has slots in the current schedule window is cooling down. The time is the earliest at which an agent can start.
- `claude at usage limit until 22:20` for each harness that is cooling down, and `claude/fable at usage limit until 22:20` for a model that cools down alone.
- `aeon at usage limit until 22:20` for an aeon resting at its limit. See [[Stall watch#Agents paused at a usage limit]].

Times are local, and a time a day or more away carries its date. The daemon compares each end with the clock whenever it refreshes the interface, so a limit goes away when it ends without waiting for a pass. While no agent can start, the status line reads `waiting for a usage limit to reset`, or `paused` when the operator paused polling.

## Keys

Panel-switch keys apply outside text-input prompts. Each page closes with the key that opened it, or `Esc`, and returns to the log. Only the log quits. Closing the daemon's terminal stops the daemon too. It does not wait for the interface once that terminal is gone, because crossterm keeps reading a closed terminal in a loop.

| Key | Context | Action |
|---|---|---|
| `m`, `g`, `c` | Outside prompts | Open the board, the graph, or the read-only machine config view. On that page, the same key goes back |
| `p`, `r` | Outside prompts | Pause or resume polling via `DaemonControl::setPollingState`. `r` while already polling runs a pass at once, and `r` while stopped is Play |
| `↑`, `↓`, `k`, `j`, mouse wheel | Log, Board, Config | Scroll log, move board selection, scroll the open thread, or scroll config |
| `k`, `j`, mouse wheel | Graph panel | Cycle graph node |
| `Enter` | Board feed | Open selected thread (`FeedViewer::get_thread`) |
| `Esc` | Open thread, prompt, board, graph, config | Close the open thread, cancel the prompt, or go back to the log |
| `t` | Open thread | Write a reply, sent with Enter (`FeedViewer::reply`) |
| `1` to `9` | Open thread with `poll` | Submit chosen option (`FeedViewer::submit_verdict`) |
| `y`, `n` | Open thread with `file_request` or `spec_draft` | Approve (`y`) or refuse (`n`) the attachment. For a spec, `n` asks for the reason first and sends the spec back with it |
| `e` | Open thread with `spec_draft` | Fetch spec via `FeedViewer::getSpec`, edit in `$EDITOR`, and save and approve it via `FeedViewer::reviseSpec`. If the text did not change, nothing is approved |
| `d`, `u` | Board feed or open thread | Dismiss or upvote the thread (`FeedViewer::set_reaction`) |
| `s` | Board feed or open thread | Ask when to bring the thread back: `1` in an hour, `2` tomorrow morning, `3` when something changes. The thread leaves the feed until then (`FeedViewer::hold`). See [[divining#Reminders]] |
| `←`, `→`, `↑`, `↓`, `Tab`, `Shift+Tab`, `0`, `Home` | Graph panel | Move focus or pan, switch projects, reset view |
| `q` | Log | Ask to quit. A second `q` calls `DaemonControl::requestShutdown` |
| `Ctrl+C` | Any | Ask to quit. A second `Ctrl+C` calls `DaemonControl::requestShutdown` |

## Engagement batching

Actions in `Panel::Board` emit engagement events into `divining`'s `attention_log` through `FeedViewer::recordEngagement`:

- High-frequency events (`feed_impression`, `scroll_skip`, `dwell_sample`) buffer in memory and flush every 3 seconds, at 64 buffered events, or on panel switch and exit.
- Immediate events (`thread_opened`, `reply_sent`, `reaction_set`, `thread_dismissed`, `reminder_set`) flush right away.

The window's [[Desktop window#Inbox page|Inbox page]] records engagement through the same method.

## Image and modes

In egregore's own window, which `EGREGORE_WINDOW` names, the interface paints the bands in cell backgrounds. In any other terminal that answers a Kitty graphics query, or whose `TERM_PROGRAM` is `ghostty` or `kitty`, the composition draws as an image over the ground color and under the text. Elsewhere, it paints cell backgrounds too. Day mode uses Studio White with Bauhaus Black ink; night mode uses Bauhaus Black with Studio White ink. `[interface] interface_mode` picks `day`, `night`, or `auto`, and the interface redraws when a running daemon applies a change to it. `[aeon] show = "aeon"` gives the aeon pane the focus of their tab instead of the interface as bare `egregore` starts, so a change to it waits for the next start.

## Log

Every log line the interface shows also appends to `daemon.log`, as [[Daemon log and console]] describes. The queue and the pass times are live status and never reach the file. When paused, the status line reads `paused`. When stopped, it reads `stopped`, or `stopping · 2 left` while two agents that were asked to stop are still mid-turn. In both states, the log shows `hit r to begin polling`.

## See also

- [[divining]]
- [[divine]]
- [[graph]]
- [[Capabilities and IPC]]
- [[Aeon]]
- [[Daemon log and console]]
- [[Herdr]]
