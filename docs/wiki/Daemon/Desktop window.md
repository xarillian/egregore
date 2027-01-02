---
summary: egregore's own window, what bare `egregore` does with it, and how the daemon's lifetime follows it.
tags: [egregore/daemon]
---
# Desktop window

`egregore-ui` is egregore's desktop window, a fork of Herdr's desktop app in `ui/`. It shows the terminals that herdr-core runs, and has its own name, home (`~/.config/egregore-ui`), and socket, so it runs beside Herdr. Both windows read the same spaces and tabs from herdr-core.

## What bare `egregore` does

`egregore` opens the window on [[#Home page\|Home]], which shows the [[Aeon|aeon]]'s session, and starts the paused daemon behind it. When the window is open and its daemon runs, `egregore` only raises the window. `egregore daemon run` does the same with a daemon that polls.

The window and the daemon run together or not at all. `egregore` starts neither, says why, and exits non-zero in these cases:

- `egregore-ui` is neither beside its own executable nor on `PATH`.
- There is no desktop: an SSH session, or Linux with neither `DISPLAY` nor `WAYLAND_DISPLAY`.
- The machine config has no `[aeon]` table, or a project does not load.

The window's `daemon.start` command runs the daemon in a terminal labelled `egregore.role=daemon`. The [[#Daemon page]] shows that terminal, and `egregore daemon log` prints what it says. Its `egregore.agents-space` label names the space made for the directory `egregore` started in, else the shown space or the first one, and the agents that the daemon starts appear in that space. A `herdr.space` label instead would make Herdr show the terminal in a tab. `egregore` waits until the daemon answers. When the daemon ends first, `egregore` prints the last line that it wrote. A daemon that waits for an unlocked password manager for longer than a minute goes on starting after `egregore` exits.

Each start of the window shows Home. The restored tabs stay behind it, and a lost connection to herdr-core does not bring Home back to the front. Without a page called Home, the window shows its last tab.

## Sidebar

The `egregore` layout's sidebar holds search, the pages, the spaces, the usage of each harness, and the running agents.

- **Pages.** A mod adds one with `page` in its `mod.json`, and it appears only while the mod's folder exists. `page.open` shows it in place of the tabs. A page belongs to no space, has no tab, and cannot be closed: the operator leaves it by selecting another page, a space, or a tab. Pages are not in the layout that Herdr shares. A tab that an earlier version saved for a page is removed at the next start, and its space stays. A page with `"sidebar": "unlisted"` is left out of the sidebar and the search.
- **Spaces.** A space stays when its last tab closes, and a new tab goes into it. The plus adds a space, and **Close** in its menu removes it with its tabs. A space with no tab asks nothing first. Herdr shows the same space with no tabs.
- **Search.** `ctrl-shift-p` finds pages, issues by number or title, spaces, agents and commands.
- **Usage.** Each harness that a role runs on, or that was used in the last 7 days, has a row with the limit that is closest to running out. A harness that has no slots by day or by night in its `[harnesses.<name>]` table counts as one that no role runs on, whatever slots its `[[role_slots]]` entries have. While the whole harness is in cooldown, the row shows when the cooldown ends instead. A harness without a source shows only its name. A click opens a card with every limit and its reset time, the running cooldowns, and the output tokens that each role and archon wrote in 7 days. The roles have the names of the workflow's steps. Sessions without a role count as **Bespoke** when the log records that egregore started them, and else as **Non-egregore**. The folded sidebar shows the percentage or the end of the cooldown, and leaves out a harness with neither. While the daemon is stopped or gives no answer, the rows show the last reading in the quiet color, without the limits and cooldowns that have ended since. [[Harnesses#Where usage limits come from]] names the source for each harness.
- **Agents.** Each row names an agent's work from its terminal's `egregore.stage` label and `egregore.issue` or `egregore.pull_request`, such as `impl-528`. The aeon comes first, and each [[Archons|archon]] with a terminal comes after it, also while it rests. A click shows the terminal. An archon that is waking and has no terminal yet has a row too, and a click on it opens [[#The Archons page]]. The daemon has no row here, because it has a page of its own, and a helper has one only while it is blocked.
- **Daemon buttons.** Stop, Play, and Pause are at the right end of the tab row, in the `daemon-buttons` mod. The button of the current state is filled, and so is Play while it waits for the undo time. Without a daemon, no button is filled. Stop shows how many agents are still on their step. Another mod can take the place of the `daemon-buttons` block in a layout of the operator's own.
- **Banner.** The pane of the terminal labelled `egregore.role=aeon` carries the name of egregore. It is hidden in a window 860 px wide or narrower. Its yellow band shows while the daemon polls, and its red band while a page has a count.

The layout the window had before is `egregore-classic`, "Classic" in Settings > Look. A layout file the operator edited stays on screen under `<name>-edited`.

## Sizes

Every border between two parts of the window or of a page moves with a drag: the sidebar, the panes, the list of the Inbox, the queue and the first item on Home, the aeon on Home in one column, the history and the session of an issue, the sections of Config, the list and the activity of Archons, and the editor of Metrics. A double click on a border inside a page gives the part its usual size again. The sizes are kept over a restart. A page draws its border with `Divider` from `divider.js`, which keeps the size in the mod's `localStorage`.

## Look

The window ships a light theme, `egregore-light`, and a dark one, `egregore-dark`, in `ui/defaults/themes`. Without a chosen theme, it shows the one that matches the system's appearance, and `appearance` in `settings.json` picks one of the two. A theme chosen in a layout or in `settings.json` stays. The Herdr 98 layout keeps its own look.

- Corners are square and nothing casts a shadow. Status dots stay round.
- The interface font is Jost and the terminal font is JetBrains Mono. Both ship with the window. On Linux, it also ships both at weights 500, 600, and 700, because its text system draws a variable font only at the default weight. `ui/scripts/weight-instances.py` makes those files from the variable fonts.
- `red` marks what needs the operator. The graph on Home also uses it for the path of the issue under the pointer. `yellow` is for a daemon that runs and for the mark of the aeon. Diffs and programs in terminals keep their own colors.
- Text in both themes has a contrast of at least 4.5 to 1. A test in `ui/src/settings.rs` checks the pairs of colors.

A `themes/egregore-light.json` or `themes/egregore-dark.json` in the window's home replaces the shipped theme of that name. `colors` in `settings.json` overrides one color.

## Window link

The window sets `EGREGORE_WINDOW` to the path of its socket in the terminals it starts on this machine. The daemon passes it on to the aeon, because `hc run` does not.

- **Lifetime.** The daemon keeps a connection to that socket. When the connection ends, the daemon ends as `egregore daemon quit` asks it to, after the step in progress. Closing the window quits it on every platform, so closing, quitting, a crash, and `kill -9` all end the daemon. Minimizing or hiding the window does not. Agents, the aeon included, keep their terminals.
- **Commands.** `egregore-ui do` and `egregore-ui ls` in such a terminal go to the window that started it, unless `EGREGORE_UI_HOME` names another.

A daemon without `EGREGORE_WINDOW`, or whose window has closed, does not start.

## Text

The window's text moves into message catalogs in the [Fluent](https://projectfluent.org) format, `ui/defaults/locales/en-US/<mod>.ftl`. Each message has an ID, and a mod draws it with `message(id, values)`. A `messages.ftl` in the window's home replaces any of them, and the window reads it again after each edit. `ui/src/messages.rs` holds the catalog.

Only the Placeholders, Prompts, and Templates pages of Config use it so far. English is the only language, and no setting selects another.

## The Config page

The **Config** page edits every setting of this computer and of each project that the machine config lists. The bar at the top selects **Global**, which is this computer, or a project. **Config** in a space's menu opens the page at the space's project, and `egregore-ui do app.config` opens it at Global.

- A setting shows the value in force. A default is faded, and a value from the machine config's `[defaults]` reads **From Global**. The tooltip of a setting names its key and its file.
- The reset button removes the key from the file. The setting then takes Global's value, or else egregore's.
- The page also edits triage rules, lints, `AGENTS.md` and `CLAUDE.md` files, `.agents/guardrails`, `.agents/protected`, and [[Templates]]. It adds and deletes the [[Templates#Issue templates|issue templates]] of a project.
- The **Placeholders** page adds, changes, and deletes [[Templates#Your own placeholders|your own placeholders]], and lists the ones that egregore fills in, which cannot be deleted.
- The **Workflow** page draws the steps that an issue passes through. A step that is turned off is dashed.
- Edits collect in a draft that closes with the window. The bar at the bottom counts the changes and lists the lines that each file gains and loses.
- egregore's own parsers check the draft. A value that they refuse shows the reason, and nothing can be saved until you change it.
- **Save** writes every changed file, or none when a file changed since the page read it. An instruction file, a list, or a template that someone else changed during your edit cannot be saved over. Comments stay. **Undo** puts back the old files and the draft.
- The **Keys** page shows where each key is kept, and takes a key or a password manager reference. The daemon saves it at once, apart from the draft. See [[Secrets#The Keys page]].
- **Save** never commits. When a project's files changed, **Commit** commits those files alone and leaves other staged files staged. It leaves out a file that git ignores, and names it.

The space's folder decides its project. A worktree's settings come from its main checkout ([[Project boundary]]). The config of a space on another machine can be read only on that machine.

The page shows only the names of MCP servers, because their definitions can hold secrets. The settings of the aeon and the archons are on [[#The Archons page]]. The keys of `[queue]` are in the Filter panel of the [[#Home page]], which **Open the filter** at the **Queue** step of a project opens. A test in `ui/scripts/config.test.ts` fails when a new key has neither a row nor an entry in its list of exceptions.

The page is the mod `ui/defaults/mods/config/`, and it uses only what every mod has. The Keys page is the one part that the window draws itself. The mod places the component `keys_page()` from the module `egregore-ui`, which only keeps the space free, and the window draws the rows over it (`ui/src/config_keys/`). A mod therefore hears no key that is typed there. The mod learns only whether a needed key is missing or locked, from `needsKey()`. A mod of your own whose page is named Config opens in its place. A saved tab that names `egregore:config`, the former list of settings, opens the page.

| Function | Use |
|---|---|
| `configPlaces()` | Every place that holds settings, with its values, rules, instruction files, templates, issue templates, and placeholders |
| `configRevision()` | How many times `configPlaces()` got a new answer |
| `projectAt(folder)` | The main checkout of a folder's repository, and its name in `[projects]` |
| `previewConfig(changes)` | What the changes would do, and why egregore would refuse them. Writes nothing. |
| `saveConfig(changes, seen)` | Writes the changes, unless a file differs from its text in `seen` |
| `needsKey()` | Whether a project needs a key that is missing or locked. False while no daemon runs |
| `message(id, values)` | The text of a message, see [[#Text]] |
| `prompts()` | The prompts, skills, and templates that egregore ships, and what each placeholder means |

These functions concern this computer. In a space on another machine, `needsKey()` still speaks of this computer. `crates/config` reads the places (`places.rs`), and it plans, checks, and writes the changes (`changes.rs`).

A space made in a project's folder has the kind `egregore-project`, which mods read as `spaces()[n].kind`. It is stored in the space document that Herdr shares, as `egregore.kind`, and Herdr keeps it unread. Mods read the settings in force for a space with `resolvedConfig(spaceId)`, which is read-only. Its `sources` name where each setting comes from: `file`, `defaults`, or `egregore`.

### The Archons page

The **Archons** page lists the aeon, the archons of this computer, and those of each project, and edits the settings of the selected one. The settings of the aeon are here and not on the Config page.

| Page of an archon | What it holds |
|---|---|
| Instructions | The prompt, skills, commands, instruction files, and MCP servers. For the aeon, `[aeon] instructions`, which egregore adds to its own prompt |
| Harness | Harness, model, effort, context limit, and fallbacks |
| Triggers | Events, the schedule, and how messages are collected. For the aeon, the check interval and what a new item in the inbox does |
| Limits | Wakes by other agents, open pull requests, CPU, and memory. The aeon has none |
| Access | Projects to change, read-only folders, permissions, and the network. The aeon has none |

- **Changes** collect until **Save**, as on [[#The Config page]], and one save covers every archon. Adding and removing an archon wait for **Save** too. A new archon gets a file and a prompt in `archons/` beside the machine config, or in `.agents/archons/` of its project. Remove deletes both, and the archon's `[[role_slots]]` and `[agents.<name>]` entries.
- **Fallbacks.** An archon's harness and model are in its own settings until it has a fallback. The first fallback moves them into a `[[role_slots]]` entry and adds a second one. Removing the last fallback moves them back.
- **Approvals.** When a project's archon asks for a host path or a permission, the same save writes the approval to the machine config. See [[Archons#What a project's archon may reach]].
- **Activity.** **Wake now**, the mailbox, and the last wakes need a daemon. The settings do not. **Open session** shows the archon's terminal, and needs a daemon only when none is open. The daemon then starts one that resumes the session. See [[Archons#Open and watch an archon]].

The page is the mod `ui/defaults/mods/archons/`. It shares the controls of the Config page, which `ui/build.rs` copies into it ([[#The page of one issue|shared files]]). A mod of your own whose page is named Archons opens in its place.

## The daemon and the Inbox

What egregore adds for mods is in a module of its own, `egregore` (`ui/defaults/egregore.d.ts`), so that it cannot collide with what Herdr adds to `herdr`. It holds `resolvedConfig`, the functions of [[#The Config page]], `pages` and `setPageCount` for the pages, `Terminal`, which draws a live terminal inside a mod's own view, `SnapScroll`, which slides between children as large as itself, with `snapBy`, `snapTo`, and `snapPosition`, `setFloatClearance` for the blocks that float over a page, fourteen functions that read egregore's daemon, ten that change the board, four that act on an archon, nine for [[Issue control|single issues]], two for [[Pull request control|held pull requests]], `recordEngagement`, `queryMetrics`, `queueChoices`, `countPassingFilter`, and `setDaemon`, which plays, pauses, or stops the daemon. These fourteen read the daemon:

| Function | Value |
|---|---|
| `daemon()` | `polling`: `polling`, `paused`, or `stopped`. `stopping` and `stopped`: how many agents were asked to stop and are still on their step, and how many of them rest now. `change`: the last change from `setDaemon`, while it can be undone |
| `archons()` | `archons`: what each archon does now, its next wake, its pending mail, and its last wakes. `changes`: the wakes, messages, and dismissals that `undo` can take back |
| `inbox()` | `threads`: the open threads in ranked order, without scores or reasons. `pinned`, `dismissed_at`, and `reminder` say what the operator did with each. A thread with a reminder is in it too, so a page leaves it out itself |
| `thread(id)` | `thread`: one thread, open or not, with its replies, attachments, and spec text |
| `work()` | `issues`: the queue and what is in progress in every polled project, each with its step, its [[Work state|conditions]], the labels of its tracker, and the `actions` that the daemon takes for it now |
| `workItem(id)` | `item`: one issue with its pull request, agents, latest spec, questions, history, and the steps it moved to |
| `graph(project)` | `graph`: the [[graph|dependency graph]] of one project |
| `mergedPullRequests(count)` | `pull_requests`: the last `count` pull requests that the daemon saw merge, the newest first |
| `workForOperator()` | `work`: each pull request held for the operator, then each issue that triage marked under-specified and no agent started, with the operator's pin or dismissal. See [[Work state#What waits for the operator]] |
| `issueChanges()` | `changes`: the last change of each issue that `undo` can take back, and each one that was not applied |
| `pullRequestChanges()` | `changes`: the last change of each held pull request, while `undo` can take it back or the daemon applies it, and each one that was not applied, with the reason |
| `mentionNames()` | `names`: who a reply can reach with `@`: the aeon, the agents that run, and the archons, each with what it is about and an agent's project |
| `usage()` | `harnesses`: each harness that a role runs on or that was used in the last 7 days, with its limits, cooldowns, and output tokens by role |
| `waitingAnswers()` | `answers`: the replies, answers, reactions, and reminders that the daemon holds, each with its state and the time left to undo it |

A mod calls one while it draws, and draws again when the value changes, within about 2 seconds of the change. The daemon serves all fourteen while it is paused or stopped. The window reads one only while a loaded copy asks for it. `work()`, `workItem()`, `graph()`, `mergedPullRequests()`, `workForOperator()`, `issueChanges()`, `pullRequestChanges()`, `mentionNames()`, and `usage()` come from `factory.sock`. Until the daemon has read its projects, `work()`, `workItem()`, and `workForOperator()` give an error, and `graph()` gives a `null` graph. Each function also gives `running` and `error`. Without a daemon, `running` is false and the value is the last one read.

A copy of a mod in a pane reads for its space, so in a space on another machine each function returns an error. A link handler reads for the space of the clicked pane. A copy outside every tab (a sidebar, a header, a popup, or a floating block) belongs to no space and reads this computer's daemon. See [[Capabilities and IPC#The client]].

`reply`, `answer`, `react`, `removeReaction`, `remind`, `removeReminder`, `reactToWork`, `removeWorkReaction`, `undo`, and `sendAgain` change the board as the operator. The daemon holds what `reply`, `answer`, `react`, and `remind` send, so that the operator can undo it. See [[divining#Held answers]]. `reactToWork` pins or dismisses an item of `workForOperator()`. See [[divining#Reactions to work]]. Each returns a promise that rejects with the reason, such as when no daemon runs, in a space on another machine, or in `egregore-ui check`.

`setDaemon(state)` rejects for the same reasons. Pause and Stop apply at once, and Play waits for the undo time. `undo` takes each of them back. See [[run#Play, Pause, and Stop from the window]].

`wakeArchon(name)`, `messageArchon(name, text)`, and `dismissMail(name, item)` act on an archon as the operator, and reject for the same reasons. The daemon holds a wake and a message for the undo time, and dismisses an item at once. `undo` takes each back. See [[Archons#Wake, message, and dismiss]].

`start(id, { skip })`, `pause(id)`, `resume(id)`, `hold(id)`, `release(id)`, `addToQueue(id)`, `removeFromQueue(id)`, and `bringBackRemoved(project)` act on single issues as the operator, and reject for the same reasons. Each resolves with what `undo` takes, and `sendAgain` sends a start or a resume that was not applied. `issuesOutsideQueue(query)` finds open issues to add. See [[Issue control]].

`approvePullRequest(work)` and `sendBackPullRequest(work)` answer a held pull request of `workForOperator()` as the operator, at the `revision` that the item has. They reject for the same reasons, and when the daemon has no login of the operator. Each resolves with what `undo` takes, and `sendAgain` sends one that was not applied. See [[Pull request control]].

`openArchonTerminal(name)` starts the archon's terminal when none is open, and resolves with its address once it is there, which can take minutes. It rejects for the same reasons, and `undo` does not take it back.

`queryMetrics(sql, { since, project })` runs one `select` on the [[Published tables]] and resolves once with `columns`, `rows`, and `cut_short`. It rejects for the same reasons, when the daemon refuses the SQL, and after 5 seconds. It draws no mod again.

`queueChoices(project)` resolves once with what the open issues of a project offer a [[Queue filter]], and `countPassingFilter(project, queue)` with how many of them pass a table that need not be saved. Both ask the tracker. They reject for the same reasons, when egregore's parser refuses the table, and after 30 seconds.

The shipped `undo` mod draws a bar for each reply, answer, reminder, or dismissal, that of a pull request or an issue included, one for each wake, message, and dismissal of an archon, one for the last change of each issue or held pull request, and one for the last change of the daemon, at the bottom center of the window, with an Undo button and the time left. An answer that was not applied keeps its bar, with **Send again** and **Discard**. The bar of an approval that was not applied gives the reason in its text. The shipped layouts float the mod with `"frame": "none"`, which draws no frame and cannot be dragged. A layout that the operator edited gets the bar once it has the same float.

`setFloatClearance({ right, bottom })` keeps the undo bar off a page's own controls. While the pane of the calling copy is on screen, a frameless block that floats at the bottom is centered over the rest of that pane.

## Home page

The `home` mod in `ui/defaults/mods/home` shows the session of the aeon, the queue, and the first item of the Inbox. The session and the banner are on the left. The queue is on the right, with the Inbox item below it. When nothing waits for the operator, the queue takes the whole right side. A page of 608 px or narrower is one column without the banner, with the Inbox item above the queue.

- **Aeon.** The page draws the live terminal of this computer that is labelled `egregore.role=aeon`. Without one, it says how to start an aeon.
- **Queue.** The tabs are **All**, **Needs you**, **Queued**, **Running**, **In review**, and **Merged**. **All** leaves out merged issues. **Find** matches the title, the project, the key, and the labels.
- **Order.** **Active first** puts the issues that wait for the operator on top, then those at a later step. **Priority** is the order in which egregore takes the issues. The others are **Newest** and **Oldest**.
- **Filter.** The panel edits the [[Queue filter]] of one project, which is what egregore takes and not what the queue shows. It says how many open issues match, or that egregore does not start until the project has a filter. A red square marks each project without one. Each change is saved to the project's `.agents/egregore.toml` at once, and egregore commits nothing. When egregore refuses a value, the panel shows the reason and the file keeps its old one. When the tracker gives no answer, the panel shows the reason in place of the count, and labels, statuses, and authors are typed. **Bring back removed** shows at the end while the project has an issue that the operator removed from the queue ([[Issue control]]).
- **Row.** Each row shows the first [[Work state|condition]] of the issue. It is red only when it waits on the operator. The red text opens the item of the Inbox that asks: a thread about the issue, or else the held pull request or the under-specified issue itself. A click on the title shows the steps and every condition.
- **Buttons of a row.** At the right end of a row are **Start now**, **Pause**, or **Resume**, then **Hold for review**, which is filled while the operator holds the issue, and then **More** with the ways to start and **Remove from the queue**. Each shows only while the daemon takes the action. An open row also has **Approve** for a held pull request, under the number of its changed lines, **Start anyway** for an under-specified issue, and **Remove**. **Remove the hold** is in **More** while review triage or the operator's hold keeps the change, because the button of the hold is not there then. See [[Issue control]] and [[Pull request control]].
- **Add an issue.** The plus button opens the `add-issue` mod, a dialog that finds an open issue by its title or number and adds it. The dialog stays open after an addition. The search has it as **Add an issue to the queue**.
- **Graph.** The page draws the issues of the queue and what blocks them, from `graph()` of each project. A dashed box is a blocker that `work()` does not list. An arrow is left out when a longer path implies it. The pointer on a box traces what blocks that issue and what it blocks. `blockers.js` places the boxes, because each project's graph has places of its own.
- **Inbox item.** It is the first item in the order of the Inbox that needs the operator: a thread with an open attachment, a held pull request, or an under-specified issue. It is answered here as in the Inbox. Refusing a spec opens the Inbox with the field for the reason. The answer buttons do nothing for 500 ms after they appear or change, because they take the place of queue rows.
- **What stays.** The tab, the order, the text in **Find**, and the **View** panel's choices are kept over a restart.

To replace the page, clone it with `mod.clone` or write a mod whose page is named Home, as for [[#The Config page]].

`openThread(id, { refuse })` in `inbox/item.js` opens the Inbox at a thread, or at a pull request or issue that it lists. It sets the shared value `inbox.open`, which the Inbox follows once for each new `at`. An item that the Inbox does not list changes nothing. The Config page opens the Filter panel on a project in the same way, with the shared value `home.filter`.

## Inbox page

The `inbox` mod in `ui/defaults/mods/inbox` is the page for everything that waits for the operator. It shows one item at a time, with the ranked list beside it, or below it in a page narrower than 900 px. An item is a thread of `inbox()`, or a held pull request or under-specified issue of `workForOperator()`. The merged pull requests follow the last item.

- **Movement.** The wheel, a touchpad, `j`, `k`, the arrow keys, and a press on a title in the list slide the page to another item, with its answer bar. The page always comes to rest on one whole item. A wheel notch moves one item, and the notches during that slide add nothing. A notch or a gesture that reaches the end of a long item stays there, and the next one goes on. A step back into a long item shows its end. Page Down, Space, and Page Up scroll a long item, and go on to the next or the previous item at its end or its top. An item that leaves is replaced without a slide. When the system asks for reduced motion, nothing slides. The page uses `SnapScroll`.
- **Answers during a slide.** Until the page comes to rest, no press or key answers an item, and typed text stays in its field.
- **Answers.** A file request and a spec have **Approve** and **Refuse**, a poll has a button for each option, and a note has **Acknowledge**. Refusing a spec asks for the reason. Each works in the feed and in the list.
- **Pull requests and issues.** Each shows why it waits, what triage said, and the size of a pull request. A held pull request has **Approve** and **Send back**. See [[Pull request control]]. An under-specified issue has **Start anyway**, which skips triage, and **Remove**. A pull request links to its page on the forge and to its issue, and both links work without the daemon.
- **Order.** Pinned items come first. Among items of equal pins, a pull request or an issue stands below the threads that ask or are urgent, and above the threads that are only to be read. Pull requests come before issues.
- **What leaves.** A thread leaves once each of its open attachments has an answer that waits. Undo brings it back, and so does an answer that was not applied. A dismissed thread stays out until it has new activity. A pull request or an issue leaves when it no longer waits. A dismissed one stays out until the pull request has a new head, or until triage judges the issue again.
- **Reminders.** The clock button beside the pin of a thread opens a menu with **In an hour**, **Tomorrow morning**, and **When something changes**. The item leaves the list and the count until then. **Reminders**, under the list, names each such thread and when it returns, and **Show now** brings one back at once. After Undo or **Show now**, the thread is the current item. See [[divining#Reminders]].
- **A second press.** After an item leaves, answer buttons and keys do nothing for 500 ms, and each press in that time starts the 500 ms again. The second click of a double click never answers.
- **Count.** The red number in the sidebar counts the threads with an open attachment, and the pull requests and issues. A thread that is only to be read is listed and not counted.
- **Keys.** `j` and `k` step, `y` and `n` answer, `1` to `9` pick an option of a poll, `t` replies, `p` pins, `d` dismisses, and `z` undoes the newest answer that waits, a held pull request's included, or a newer pin or dismissal of a pull request or an issue. On a pull request or an issue, `y` presses its first button, and `n`, `t`, and the digits do nothing.
- **Mentions.** `@` at the start of a word in the reply field opens a list of the aeon (when the [[Machine config]] turns it on), the agents that run, and the archons. More letters narrow it by name or by what the agent works on. The arrow keys move through it, **Enter** and **Tab** write the picked name, and **Escape** closes it. The page marks each mention in the operator's replies. When the typed name is work that no agent in the list does, no row is picked, so **Enter** sends the reply as typed. The field for the reason of a refusal has no list. See [[Divining bridges#Mentions]].
- **Engagement.** The page records the events of the [[divining#Attention log]], except `dwell_sample`. A thread counts as opened after 2 seconds in the feed, or at once when the operator picks, answers, or replies to it. The page records nothing for a pull request or an issue.
- **No daemon.** The page shows the error above the last items and disables the buttons that change the board.

A thread about an issue links the issue numbers in its text to the issues of its project. A thread about a pull request, or one whose [[divining#What a thread is about|reference]] has no kind, links only the issues with a `unique_key`, because on GitLab the number can also be that of a pull request. A link to an issue that `work()` lists opens [[#The page of one issue]]. Any other link opens the forge.

A pull request that the lints hold, an issue that triage asks about, and work whose agent kept stalling are threads, so they are not among the pull requests and issues of `workForOperator()`. A mod of the operator with a `page` of its own can take the page's place, and `mod.clone` copies the shipped one to start from.

## Daemon page

The `daemon` mod in `ui/defaults/mods/daemon` is below the Inbox in the sidebar. It draws the live terminal of this computer that is labelled `egregore.role=daemon`, which prints the daemon's log. Without one, it says how to start a daemon. A click gives the terminal the keyboard. `ctrl-c` there asks the daemon to stop, as in any terminal, and a second one ends it at once.

## The page of one issue

The `item` mod in `ui/defaults/mods/item` shows one issue of `work()`: its step, its conditions, what waits for the operator, its spec, the session of its agent, and its history. The search and the issue numbers on Home and in the Inbox open it with `page.open`. It is unlisted, and the window has one of it, which changes to the next issue that is opened.

- **Tabs.** **Question** has the threads about the issue, one at a time. **Question** is also the tab of an under-specified issue, with **Start anyway** and **Remove**. **Review** has why review triage, the lints, or the operator hold the pull request, with a link to the forge and no diff, and **Approve** takes off the operator's own hold. **Session** is the live terminal of the agent that fits the step. **Spec** has the latest revision, and Approve and Refuse while it waits for the operator.
- **Buttons.** The head has the same buttons as a row on [[#Home page|Home]].
- **Which tab shows.** What waits for the operator shows first. A tab that the operator picks stays until the issue moves to another step or another thread waits first.
- **Typing.** A thread stays on screen while the operator types in its field, even when another one ranks above it. Another thread that takes the place of the shown one ignores answers for 500 ms.
- **Mentions.** The reply field lists the agents after an `@`, as the one of the Inbox does, and the page marks each mention.
- **Which threads.** A thread is about the issue when its subject is the issue, or when it puts a question of the issue's agents on the board. A thread about the issue's open pull request counts for the issue too. The kind of the thread's [[divining#What a thread is about|reference]] says which of the two its number names. A reference without a kind can name either, so it counts only when the issue has a `unique_key`. A thread with a spec is always about the issue of that spec. A thread that is dismissed or has a reminder is not shown.
- **History.** Each visit to a step has a heading with how long it took. `history.js` turns the changes in the ledger into sentences, and leaves out those that only egregore needs. A change it does not know shows its field and value. The ledger records only the rulings on a spec that `egregore spec review` gives. The operator's verdict on the board comes from the `ruling` of the latest spec, so one on an earlier revision is missing.
- **After the merge.** Once `work()` no longer lists the issue, the page keeps the last state it read, without the conditions and the live session.

A mod can only import from its own folder, so `ui/build.rs` embeds the files that several pages share in the folder of each. `SHARED_FILES` lists them:

| Source | Copied to | Files |
|---|---|---|
| `inbox/` | `item/`, `home/` | `answering.js`, `item.js`, `items.js`, `mentions.js`, `picker.js` |
| `item/` | `home/` | `acts.js`, `drawing.js`, `work.js` |
| `home/` | `item/` | `menus.js` |
| `home/` | `add-issue/` | `keys.js` |
| `sheet-pane/` | `home/` | `banner.js` |
| `inbox/` | `item/`, `home/`, `archons/`, `metrics/`, `config/` | `divider.js` |
| `config/` | `archons/` | `controls.js`, `drafting.js`, `fields.js`, `library.js`, `models.js`, `page.js`, `prompts.js`, `savebar.js`, `settings.js`, `shipped.js`, `values.js` |
| `config/` | `home/` | `controls.js`, `drafting.js`, `fields.js`, `library.js`, `savebar.js`, `settings.js`, `shipped.js`, `values.js`, `waiting.js` |
| `config/` | `item/` | `waiting.js` |

`Terminal` only registers what it draws, in `ui/src/mods/embedded_terminals.rs`. The window attaches and detaches the terminals after the draw. The same terminal can be in a tab and on the page at once.

`SnapScroll` is in `ui/src/mods/snap_scroll.rs`. The window keeps the place of each area by the copy of the mod and the `id`, moves it with each frame without running the mod, and redraws the mod only when `snapPosition` changes.

## The Metrics page

The `metrics` mod in `ui/defaults/mods/metrics` draws dashboards of charts over the [[Published tables]]. It ships three, in this order: **Usage**, **Issues**, and **Skills**. The top of the page sets the time (7 days, 30 days, or all time) and the project for every chart.

- **Charts.** A chart is a title, a type, and a query. The editor beside the charts makes the query with menus, or takes SQL. A query that fails keeps the last chart that worked, shows its error, and cannot be saved. Outside the editor, the error is in the chart. A chart without data says what is missing.
- **Reading a chart.** The pointer or the keyboard on a mark shows its values. The button beside the title shows the chart as a table. A chart has four colors at most, and the rest of a split is **Other**. In a chart made with the menus, a series keeps its color when the time or the project changes. In one from SQL, the colors follow the order of the current answer. A grid has five steps of one color instead.
- **Files.** Each dashboard is one JSON file, and `ui/defaults/AGENTS.md` has the format. `mods/<mod>/dashboards/` holds those of a mod, and `dashboards/` in the window's home holds the operator's own.
- **Copies.** egregore restores the shipped mods on every start, so a change to a mod's dashboard is saved as a copy in `dashboards/<mod>/`, which the page shows instead. **Restore the original** deletes the copy. A copy does not get what a later version changes in the original.
- **Undo.** A bar offers to undo the last save or removal for 8 seconds. It writes the old file back.
- **New data.** The page asks again every 5 minutes while it is on screen, when the daemon starts again after a failure, and when the day changes. It asks one query at a time. A dashboard file that another program saves appears at once. If it changes or removes the chart in the editor, the draft can no longer be saved.
- **Limits.** `queryMetrics` returns 2,000 rows at most, and a chart of a longer answer says so.

A mod reads files only below the login home, so `listed_folders` in `ui/src/mods.rs` lets this mod list `mods/` and `dashboards/` of a window home elsewhere. A clone of the mod whose page is also named Metrics takes its place, shows the same copies, and adds no second set of dashboards. In a window home outside the login home, a clone has no such permission and shows an error.

## Mod API version

The functions that mods import from `herdr`, `egregore`, and `gpui-kit` share one version, a whole number that starts at 1. A mod reads it with `apiVersion()`, and `api_version` in its `mod.json` names the version that it needs. The window supports one version at a time.

| `api_version` of the mod | What the window does |
|---|---|
| The supported version, or none | Loads the mod |
| Any other version | Does not load the mod. Its place and `egregore-ui status` show both versions. Every other mod runs |

- A running mod whose `mod.json` changes to an unsupported version keeps its old code and reports the error. It stops when the window restarts its mods, which it does when their memory is nearly used up.
- A page that needs an unsupported version does not replace the shipped page of the same name.
- `@deprecated` in the declarations marks a function and names its replacement. The function works until the next version, and `egregore-ui check` prints each use.
- `mod-api-changelog.md`, in the window's home, says what to change for each version.

`ui/scripts/api-version.ts` fails when a declaration is removed or changed without the next version. `ui/AGENTS.md` has the steps to deprecate a function and to raise the version.

## Installing

`cargo install --locked --path ui` installs the window from a checkout. From then on, `cargo xtask install` and [[update]] replace it together with `egregore`. `egregore-ui --version` prints the commit it was built from.

## See also

- [[Herdr]]
- [[run]]
- [[Workspace and distribution]]
