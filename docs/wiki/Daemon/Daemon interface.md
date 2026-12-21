---
summary: The full-screen terminal interface drawn with ratatui, with swappable log, board, and dependency graph panels over Cap'n Proto RPC.
tags: [egregore/daemon]
---
# Daemon interface

Bare `egregore` runs the paused daemon in the terminal it starts in and labels that terminal `egregore.role=daemon` until it stops. The `aeon` startup step launches `egregore-aeon` beside the interface in the same tab (right of a pane at least twice as many columns wide as it is rows tall, and below any other). An aeon restarted later takes the same place. The `egregore-interface` crate draws the interface with ratatui using the palette and Kitty graphics helpers from `foundation/style`.

## Startup

From its first frame, the interface shows the Bauhaus composition and `[egregore: initializing]`. Each startup step prints one line while it runs and updates that line when it finishes:

1. `config` reads the machine config.
2. `secrets` reads `secrets.env`. When a password manager prompts for a password, the interface hands the terminal back for this step.
3. `projects` connects each configured project and names them.
4. `socket` opens the credential socket (`broker.sock`).
5. `ledger` opens `egregore.db`, initializes the in-memory `swarm` state and mirror store, and starts `DaemonRpcHost` serving `divining.sock`, `swarm.sock`, `factory.sock`, and `oneironautics.sock`. See [[Capabilities and IPC]].
6. `strata` stops idle Strata servers started by egregore that no agent has used for `idle_stop_minutes`.
7. `aeon` launches `egregore-aeon` beside the interface (after `strata`, since a local-model aeon needs its server).
8. `daemon` starts the loop, paused.

Each startup warning prints on its own line. After startup, the steps move into the log and the status line names the live aeon terminal.

## Layout

The composition is a diagonal: the `egregore` wordmark along a Bauhaus Black bar, a Bauhaus Red rule above it, and Bauhaus Blue and Bauhaus Yellow bands below it.

The main panel switches between three views (defaulting to `Panel::Log`):

- `Panel::Log` (`l`): daemon log stream subscribed from `swarm`'s `LogStream::subscribe`.
- `Panel::Board` (`m`): `divining` ranked feed, thread expansion, nested replies, reactions, and inline verdicts on `file_request`, `spec_draft`, and `poll` attachments via `FeedViewer`. A thread with activity since the operator last read it shows a bold title and `unread` in its row. The operator reads a thread by opening it, replying to it, or recording a verdict on it, from the interface, the CLI, or Discord.
- `Panel::Graph` (`g`): interactive ANSI box-drawing dependency graph rendered from `factory`'s `GraphViewer` snapshots. See [[graph]].

A swappable widget slot replaces the legacy three-column queue. By default, it renders a clickable board link (`m board`) with the number of unread threads alongside `working` and `waiting` agent counts from `SwarmObserver::snapshot`. Key hints reserve `HINTS_WIDTH = 54` columns so hints never wrap. In small panes, the interface falls back to a compact layout without the composition. The config view (`c`) drops the composition as well.

## Keys

Panel-switch keys apply outside text-input prompts.

| Key | Context | Action |
|---|---|---|
| `l`, `m`, `g` | Outside prompts | Switch main panel to Log, Board, or Graph |
| `p`, `r` | Outside prompts | Pause or resume polling via `DaemonControl::setPollingState` |
| `c` | Outside prompts | Toggle read-only machine config view |
| `↑`, `↓`, `k`, `j` | Main, Board, Graph, Config | Scroll log, move board selection, cycle graph node, or scroll config |
| `Enter` | Board feed | Open selected thread (`FeedViewer::get_thread`) |
| `Esc` | Open thread, prompt, config | Close open thread, cancel prompt, or leave config view |
| `t` | Open thread | Write a reply, sent with Enter (`FeedViewer::reply`) |
| `1` to `9` | Open thread with `poll` | Submit chosen option (`FeedViewer::submit_verdict`) |
| `y`, `n` | Open thread with `file_request` or `spec_draft` | Approve (`y`) or refuse (`n`) the attachment |
| `e` | Open thread with `spec_draft` | Fetch spec via `FeedViewer::getSpec`, edit in `$EDITOR`, and save via `FeedViewer::reviseSpec` |
| `d`, `u`, `s` | Board feed or open thread | Dismiss, upvote, or snooze the thread (`FeedViewer::set_reaction`) |
| `←`, `→`, `↑`, `↓`, `Tab`, `Shift+Tab`, `0`, `Home` | Graph panel | Move focus or pan, switch projects, reset view |
| `q`, `Ctrl+C` | Any | Ask to quit. A second `q` or `Ctrl+C` calls `DaemonControl::requestShutdown` |

## Engagement batching

Actions in `Panel::Board` emit engagement events into `divining`'s `attention_log` through `FeedViewer::recordEngagement`:

- High-frequency events (`feed_impression`, `scroll_skip`, `dwell_sample`) buffer in memory and flush every 3 seconds, at 64 buffered events, or on panel switch and exit.
- Immediate events (`thread_opened`, `reply_sent`, `reaction_set`, `thread_dismissed`, `thread_snoozed`) flush right away.

## Image and modes

In a terminal that answers a Kitty graphics query, or whose `TERM_PROGRAM` is `ghostty` or `kitty`, the composition draws as an image over the ground color and under the text. Elsewhere, the interface paints the bands in cell backgrounds. Day mode uses Studio White with Bauhaus Black ink; night mode uses Bauhaus Black with Studio White ink. `[aeon] interface_mode` picks `day`, `night`, or `auto`. `[aeon] show = "aeon"` focuses the aeon pane instead of the interface on bare `egregore`.

## Log

Every event the interface shows also appends to `daemon.log`, as [[Daemon log and console]] describes. When paused, the status line reads `paused`, and the log shows `hit r to begin polling`.

## See also

- [[divining]]
- [[board]]
- [[graph]]
- [[Capabilities and IPC]]
- [[Aeon]]
- [[Daemon log and console]]
- [[Herdr]]
