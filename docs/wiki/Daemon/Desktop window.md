---
summary: egregore's own window, what bare `egregore` does with it, and how the daemon's lifetime follows it.
tags: [egregore/daemon]
---
# Desktop window

`egregore-ui` is egregore's desktop window, a fork of Herdr's desktop app in `ui/`. It shows the terminals that herdr-core runs, and has its own name, home (`~/.config/egregore-ui`), and socket, so it runs beside Herdr. Both windows read the same spaces and tabs from herdr-core.

## What bare `egregore` does

| Where it runs | What it does |
|---|---|
| A plain console, or a terminal in Herdr | Opens or raises the window, which runs the [[Daemon interface]] |
| A terminal of the window | Runs the interface in that terminal |
| A machine without `egregore-ui` | Runs the interface in a Herdr terminal, and prints how to install the window |
| No desktop: an SSH session, or Linux with neither `DISPLAY` nor `WAYLAND_DISPLAY` | Runs the interface in a Herdr terminal |

It looks for `egregore-ui` beside its own executable, then on `PATH`. The window's `interface.start` command puts the interface to the left of a running aeon's pane. Without one, the interface gets a tab in the space made for the directory `egregore` started in, or a new space. The pane closes when the interface ends.

While a daemon runs in the window, bare `egregore` raises the window on that daemon's interface and exits 0. While one runs anywhere else, it starts nothing and exits non-zero.

## Sidebar

The `egregore` layout's sidebar holds search, the pages, the spaces, the usage of each harness, and the running agents.

- **Pages.** A mod adds one with `page` in its `mod.json`, and it appears only while the mod's folder exists. `page.open` shows it in a tab. A page with `"sidebar": "unlisted"` is left out of the sidebar and the search.
- **Search.** `ctrl-shift-p` finds pages, issues by number or title, spaces, agents and commands.
- **Usage.** Each harness that a role runs on, or that was used in the last 7 days, has a row with the limit that is closest to running out. While the whole harness is in cooldown, the row shows when the cooldown ends instead. A harness without a source shows only its name. A click opens a card with every limit and its reset time, the running cooldowns, and the output tokens that each role and archon wrote in 7 days. The folded sidebar shows the percentage or the end of the cooldown, and leaves out a harness with neither. While the daemon is stopped or gives no answer, the rows show the last reading in the quiet color, without the limits and cooldowns that have ended since. [[Harnesses#Where usage limits come from]] names the source for each harness.
- **Agents.** Each row names an agent's work from its terminal's `egregore.stage` label and `egregore.issue` or `egregore.pull_request`, such as `impl-528`. The aeon comes first. The daemon has no row, and a helper has one only while it is blocked.
- **Daemon buttons.** Stop, Play, and Pause are at the right end of the tab row, in the `daemon-buttons` mod. The button of the current state is filled, and so is Play while it waits for the undo time. Without a daemon, no button is filled. Stop shows how many agents are still on their step. Another mod can take the place of the `daemon-buttons` block in a layout of the operator's own.
- **Banner.** The pane of the terminal labelled `egregore.role=aeon` carries the name of egregore. It is hidden in a window 860 px wide or narrower. Its yellow band shows while the daemon polls, and its red band while a page has a count.

The layout the window had before is `egregore-classic`, "Classic" in Settings > Look. A layout file the operator edited stays on screen under `<name>-edited`.

## Look

The window ships a light theme, `egregore-light`, and a dark one, `egregore-dark`, in `ui/defaults/themes`. Without a chosen theme, it shows the one that matches the system's appearance, and `appearance` in `settings.json` picks one of the two. A theme chosen in a layout or in `settings.json` stays. The Herdr 98 layout keeps its own look.

- Corners are square and nothing casts a shadow. Status dots stay round.
- The interface font is Jost and the terminal font is JetBrains Mono. Both ship with the window.
- `red` marks what needs the operator. `yellow` is for a daemon that runs and for the mark of the aeon. Diffs and programs in terminals keep their own colors.
- Text in both themes has a contrast of at least 4.5 to 1. A test in `ui/src/settings.rs` checks the pairs of colors.

A `themes/egregore-light.json` or `themes/egregore-dark.json` in the window's home replaces the shipped theme of that name. `colors` in `settings.json` overrides one color.

## Window link

The window sets `EGREGORE_WINDOW` to the path of its socket in the terminals it starts on this machine. The daemon passes it on to the aeon, because `hc run` does not.

- **Lifetime.** A looping daemon in a terminal of the window keeps a connection to that socket. When the connection ends, the daemon ends as `egregore daemon quit` asks it to, after the step in progress. Closing the window quits it on every platform, so closing, quitting, a crash, and `kill -9` all end the daemon. Minimizing or hiding the window does not. Agents, the aeon included, keep their terminals.
- **Images.** The window draws no Kitty images, so the interface paints its composition in cell backgrounds there.
- **Commands.** `egregore-ui do` and `egregore-ui ls` in such a terminal go to the window that started it, unless `EGREGORE_UI_HOME` names another.

A daemon in a terminal without `EGREGORE_WINDOW`, or in one that outlived its window, runs on its own.

## Config of a space

**Config** in a space's menu lists each setting in force for that space, the project's manifest above the machine config. **Config** in the machines menu lists the machine config alone, and `egregore-ui do app.config` opens either. Defaults are grey. A project setting that comes from the machine config's `[defaults]` reads **From Global**. Only a setting the project sets has a reset control, labeled **Use Global's** when `[defaults]` holds the key and **Use the default** otherwise. Clicking a setting shows its description and a control that writes that one key, so comments and the other lines stay as they are. A refused value shows its reason and leaves the file alone. An edit from an editor shows in the open list.

- The space's folder decides the project. A worktree's settings come from its main checkout ([[Project boundary]]).
- A space on another machine has no config here, and its list says so.
- The list is generated from the schemas in `crates/config`. An optional key without a default appears once the file sets it, as do the keys of an absent table such as `[aeon]`.

A space made in a project's folder has the kind `egregore-project`, which mods read as `spaces()[n].kind`. It is stored in the space document that Herdr shares, as `egregore.kind`, and Herdr keeps it unread. Mods read the settings with `resolvedConfig(spaceId)`, which is read-only. Its `sources` name where each setting comes from: `file`, `defaults`, or `egregore`.

The list is a GPUI view that layouts name `egregore:config`, as they name a mod. `ui/src/panels.rs` holds these names and looks them up before mods. Herdr reports that name as a missing mod.

## The daemon and the Inbox

What egregore adds for mods is in a module of its own, `egregore` (`ui/defaults/egregore.d.ts`), so that it cannot collide with what Herdr adds to `herdr`. It holds `resolvedConfig`, `pages` and `setPageCount` for the pages, `Terminal`, which draws a live terminal inside a mod's own view, `setFloatClearance` for the blocks that float over a page, nine functions that read egregore's daemon, six that change the board, `recordEngagement`, and `setDaemon`, which plays, pauses, or stops the daemon. These nine read the daemon:

| Function | Value |
|---|---|
| `daemon()` | `polling`: `polling`, `paused`, or `stopped`. `stopping` and `stopped`: how many agents were asked to stop and are still on their step, and how many of them rest now. `change`: the last change from `setDaemon`, while it can be undone |
| `inbox()` | `threads`: the open threads in ranked order, without scores or reasons. `pinned` and `dismissed_at` say what the operator did with each |
| `thread(id)` | `thread`: one thread, open or not, with its replies, attachments, and spec text |
| `work()` | `issues`: the queue and what is in progress in every polled project, each with its step and [[Work state|conditions]] |
| `workItem(id)` | `item`: one issue with its pull request, agents, latest spec, questions, history, and the steps it moved to |
| `graph(project)` | `graph`: the [[graph|dependency graph]] of one project |
| `mergedPullRequests(count)` | `pull_requests`: the last `count` pull requests that the daemon saw merge, the newest first |
| `usage()` | `harnesses`: each harness that a role runs on or that was used in the last 7 days, with its limits, cooldowns, and output tokens by role |
| `waitingAnswers()` | `answers`: the replies, answers, and reactions that the daemon holds, each with its state and the time left to undo it |

A mod calls one while it draws, and draws again when the value changes, within about 2 seconds of the change. The daemon serves all nine while it is paused or stopped. The window reads one only while a loaded copy asks for it. `work()`, `workItem()`, `graph()`, `mergedPullRequests()`, and `usage()` come from `factory.sock`. Until the daemon has read its projects, `work()` and `workItem()` give an error, and `graph()` gives a `null` graph. Each function also gives `running` and `error`. Without a daemon, `running` is false and the value is the last one read.

A copy of a mod in a pane reads for its space, so in a space on another machine each function returns an error. A link handler reads for the space of the clicked pane. A copy outside every tab (a sidebar, a header, a popup, or a floating block) belongs to no space and reads this computer's daemon. See [[Capabilities and IPC#The client]].

`reply`, `answer`, `react`, `removeReaction`, `undo`, and `sendAgain` change the board as the operator. The daemon holds what `reply`, `answer`, and `react` send, so that the operator can undo it. See [[divining#Held answers]]. Each returns a promise that rejects with the reason, such as when no daemon runs, in a space on another machine, or in `egregore-ui check`.

`setDaemon(state)` rejects for the same reasons. Pause and Stop apply at once, and Play waits for the undo time. `undo` takes each of them back. See [[run#Play, Pause, and Stop from the window]].

The shipped `undo` mod draws a bar for each reply, answer, or dismissal, and one for the last change of the daemon, at the bottom center of the window, with an Undo button and the time left. An answer that was not applied keeps its bar, with **Send again** and **Discard**. The shipped layouts float the mod with `"frame": "none"`, which draws no frame and cannot be dragged. A layout that the operator edited gets the bar once it has the same float.

`setFloatClearance({ right, bottom })` keeps the undo bar off a page's own controls. While the pane of the calling copy is on screen, a frameless block that floats at the bottom is centered over the rest of that pane.

## Inbox page

The `inbox` mod in `ui/defaults/mods/inbox` is the page for everything that waits for the operator. It shows one thread of `inbox()` at a time, with the ranked list beside it, or below it in a page narrower than 900 px. The merged pull requests follow the last item.

- **Answers.** A file request and a spec have **Approve** and **Refuse**, a poll has a button for each option, and a note has **Acknowledge**. Refusing a spec asks for the reason. Each works in the feed and in the list.
- **What leaves.** An item leaves once each of its open attachments has an answer that waits. Undo brings it back, and so does an answer that was not applied. A dismissed thread stays out until it has new activity.
- **A second press.** After an item leaves, answer buttons and keys do nothing for 500 ms, and each press in that time starts the 500 ms again. The second click of a double click never answers.
- **Count.** The red number in the sidebar counts the threads with an open attachment. A thread that is only to be read is listed and not counted.
- **Keys.** `j` and `k` step, `y` and `n` answer, `1` to `9` pick an option of a poll, `t` replies, `p` pins, `d` dismisses, and `z` undoes the newest answer that waits.
- **Engagement.** The page records the same events as the [[Daemon interface#Engagement batching]], except `dwell_sample` and `thread_snoozed`. A thread counts as opened after 2 seconds in the feed, or at once when the operator picks, answers, or replies to it.
- **No daemon.** The page shows the error above the last items and disables the buttons that change the board.

An issue number that `work()` lists opens [[#The page of one issue]]. Any other number opens the forge.

Held pull requests and issues that need detail are not threads, so the page does not list them. A mod of the operator with a `page` of its own can take the page's place, and `mod.clone` copies the shipped one to start from.

## The page of one issue

The `item` mod in `ui/defaults/mods/item` shows one issue of `work()`: its step, its conditions, what waits for the operator, its spec, the session of its agent, and its history. The search and the issue numbers in the Inbox open it with `page.open`. It is unlisted, and it has one tab, which changes to the next issue that is opened.

- **Tabs.** **Question** has the threads about the issue, one at a time. **Review** has why review triage or the lints hold the pull request, with a link to the forge and no diff. **Session** is the live terminal of the agent that fits the step. **Spec** has the latest revision, and Approve and Refuse while it waits for the operator.
- **Which tab shows.** What waits for the operator shows first. A tab that the operator picks stays until the issue moves to another step or another thread waits first.
- **Typing.** A thread stays on screen while the operator types in its field, even when another one ranks above it. Another thread that takes the place of the shown one ignores answers for 500 ms.
- **Which threads.** A thread is about the issue when its subject is the issue, or when it puts a question of the issue's agents on the board. A thread by the factory without a spec names a pull request, so it counts for the issue of that pull request.
- **History.** Each visit to a step has a heading with how long it took. `history.js` turns the changes in the ledger into sentences, and leaves out those that only egregore needs. A change it does not know shows its field and value. The ledger records only the rulings on a spec that `egregore spec review` gives. The operator's verdict on the board comes from the `ruling` of the latest spec, so one on an earlier revision is missing.
- **After the merge.** Once `work()` no longer lists the issue, the page keeps the last state it read, without the conditions and the live session.

A mod can only import from its own folder, so `ui/build.rs` embeds the files that draw and answer threads in both `inbox/` and `item/`. Their source is in `inbox/`.

`Terminal` only registers what it draws, in `ui/src/mods/embedded_terminals.rs`. The window attaches and detaches the terminals after the draw. The same terminal can be in a tab and on the page at once.

## Installing

`cargo install --locked --path ui` installs the window from a checkout. From then on, `cargo xtask install` and [[update]] replace it together with `egregore`. `egregore-ui --version` prints the commit it was built from.

## See also

- [[Daemon interface]]
- [[Herdr]]
- [[run]]
- [[Workspace and distribution]]
