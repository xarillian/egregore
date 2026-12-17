---
summary: The full-screen interface the daemon draws in the terminal bare `egregore` runs in, where the maintainer answers decisions, approvals, and spec reviews.
tags: [egregore/daemon]
---
# Daemon interface

Bare `egregore` runs the paused daemon in the terminal it starts in, and labels that terminal `egregore.role=daemon` until it stops. The daemon draws its startup, its log, and what waits on the maintainer there, and the maintainer answers there. The `demiurge` startup step starts the demiurge with no Herdr tab of its own and shows it in a new pane beside the interface's, in the same tab. The new pane goes right of a pane at least twice as many columns wide as it is rows tall, and below any other. It appears as soon as the demiurge's terminal starts, so a prompt it opens with can be answered there. A demiurge the daemon restarts later takes the same place. The interface replaces the [[Decision panes]], which bare `egregore` no longer opens. The `egregore-interface` crate draws it with ratatui.

## Startup

From its first frame, the interface shows the composition and `[egregore: initializing]`. Each startup step prints one line while it runs and updates that line when it finishes:
1. `config` reads the machine config.
2. `secrets` reads the secrets file. When a password manager will ask for a password, the interface hands the terminal back for this step and prints one line for each, such as `Unlock Bitwarden to read FORGEJO_TOKEN.` A Bitwarden reference asks only when `BW_SESSION` is unset.
3. `projects` connects each project and names them.
4. `socket` opens the credential socket.
5. `ledger` opens the ledger.
6. `strata` tends the Strata servers.
7. `demiurge` reads `summoning demiurge` while it starts the demiurge beside the interface, and `demiurge summoned` with the demiurge's terminal when it finishes. It comes after `strata`, since a demiurge on a local model needs its Strata server.
8. `daemon` starts the loop, paused.

Each startup warning prints as its own line. Once startup is over, the steps become the first lines of the log, and the status line reads `the demiurge is watching` with the demiurge's terminal.

## Layout

The composition is a diagonal: the `egregore` wordmark along a Bauhaus Black bar, a Bauhaus Red rule above it, and Bauhaus Blue and Bauhaus Yellow bands below it. The Bauhaus Red rule shows while a decision waits. The Bauhaus Yellow band shows while the daemon polls.

The log sits in a rectangle that stops before the bar. The queue holds three kinds in their own columns, each headed by a chip with its colour, its shape, the column's name, and the number waiting:
- Decisions are Bauhaus Red, marked ■, under `decisions`.
- Approvals are Bauhaus Yellow with Bauhaus Black text, marked ▲, under `approvals`.
- Spec reviews are Bauhaus Blue, marked ●, under `specs`.

Below the queue, counts give the agents working, waiting, and stalled, and name each stalled agent. The queued count is the number of issues the last finished pass held back from dispatch, counted from its `IssueWaiting` events. It reads `–` until a pass finishes, so it stays unknown while the daemon is paused. Every other agent is a count, so the layout does not grow with the number of agents. Workshop Gold marks the thing in hand, the open item and the running startup step. Concrete carries time and structure, such as timestamps, ages, and key hints.

In a pane wider than three times its height, the queue sits right of the log. Otherwise the queue sits above it. A pane too narrow for a log after the bar stacks the queue, the log, and the key hints above the bar, which needs 55 columns: 49 for the widest line of key hints and 3 on each side. A smaller pane falls back to a compact form without the composition, where the log starts under the queue's last row. The config view drops the composition too. The interface redraws when the pane is resized.

## Keys

The interface reads these keys:

| Key | Action |
|---|---|
| `r`, `p` | Resume or pause polling, as `egregore daemon run` and `egregore daemon pause` do |
| `a`, `s`, `d` | Open the oldest approval, spec review, or decision |
| `1` to `9` | Answer the open decision with that option |
| `t` | Write an answer to the open decision, sent with Enter |
| `y`, `n` | Approve or refuse the open approval, or approve the open spec |
| `e` | Open the open spec in `$EDITOR` and submit the saved copy as its revision |
| `c` | Show the machine config, read-only, scrolled with the arrow keys or `j` and `k`, and closed with `c`, `q`, or `Esc` |
| `Esc` | Close the open item |
| `↑`, `↓`, `k`, `j` | Scroll the log back and forward, one entry at a time |
| `q`, `Ctrl+C` | Ask to quit. A second `q` or `Ctrl+C` quits and stops the daemon, and any other key stays |

The interface records answers through the same commands the [[Decision panes]] ran: `egregore decision answer <id> -- <text>`, `egregore decision answer <id> --verdict approve|refuse`, and `egregore spec review <issue> --approve` or `--revise <file>` in the project's checkout. It reads what waits every two seconds from `egregore decision list --format json` and `egregore spec pending --format json`, and counts agents from `hc ls`.

## Image and modes

In a terminal that answers a Kitty graphics query, or whose `TERM_PROGRAM` is `ghostty` or `kitty`, the composition is an image drawn over the cell backgrounds and under the text. Herdr names itself Ghostty but does not answer the query. Every cell carries the ground colour, and the image leaves bare ground transparent, so chips keep their colour and Herdr extends the ground into the pane's padding. Elsewhere, the interface paints the bands in cell backgrounds. Day mode has a Studio White ground with Bauhaus Black ink, and night mode has a Bauhaus Black ground with Studio White ink. `[demiurge] interface_mode` picks `day`, `night`, or `auto`, where `auto` takes night on a dark terminal background and day otherwise. `[demiurge] show = "demiurge"` makes bare `egregore` focus the demiurge's pane in place of the interface's.

## Log

Every event the interface's log shows also goes to `daemon.log`, as [[Daemon log and console]] describes. While the daemon is paused, the status line reads `paused`. A pause shows once in the log, as `paused` with `hit r to begin polling`, where `daemon.log` names `egregore daemon run` instead. The `daemon` startup step reads `started`, or `started, polling` when the ledger already says to poll. Lines the daemon loop writes to its error stream show as warnings in the log.

The log follows its newest entry. A blank row comes before each `pass` line, which opens a pass, and on each side of an entry that wraps. A pass's summary line reads `done`. Scrolled back, the log's last row counts the newer entries it leaves out, as `↓ 3 newer`, and keeps showing the same entries while new ones arrive.

## See also

- [[Demiurge]]
- [[Daemon log and console]]
- [[Decision panes]]
- [[Herdr]]
