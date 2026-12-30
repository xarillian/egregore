---
summary: How an archon runs in its terminal, where an archon is defined, what a project's archon may reach, how an archon changes projects, and how work on its pull requests reaches it.
tags: [egregore/aeon]
---
# Archons

An archon is a long-lived agent that tends a domain. The [[Machine config]], a file of its own beside it, or a file in a project defines it. Its session runs in a Herdr terminal that stays open between its turns. It works in a folder of its own under `$XDG_STATE_HOME/egregore/archons/<name>/`, inside the [[Servitor sandbox#The archon sandbox|archon sandbox]]. An archon can also change code: it asks the daemon for a worktree, commits there, and opens a pull request that stays its own until the end.

## How an archon runs

The first wake of an archon starts its harness in a Herdr terminal, in the operator's workspace. The archon has no other way to run. The terminal is not a child of the daemon, so it stays open while the archon has nothing to do, and while the daemon is paused, quits, or restarts.

The label `egregore.archon` holds the archon's full name, and the daemon finds the terminal by it. Herdr's own name for the terminal is the archon's name, or its last 25 characters and a hash when the name is over 32 characters. A daemon that does not run inside a Herdr space gives the terminal no tab. The window's sidebar still lists the archon, and a click gives it a tab.

### Wakes

A thread of its own wakes the archons, so a long pass does not hold up a wake. It looks every 10 seconds whether an archon is due, and at once after a wake from the operator or another agent. What wakes an archon, how messages are grouped, and how replies are paced is in [[Usage optimization#Agent wake limit]] and the `wake` keys of the [[Machine config]].

The daemon types each wake into the terminal as one message.

- **While the operator types:** the wake waits until the prompt box is empty. The daemon never changes or submits a draft.
- **While the terminal is busy:** a turn that the operator started, or a question of the harness, holds the wake back. It stays in the mailbox, and the daemon looks again after 60 seconds.
- **When the terminal is closed:** the next wake opens a new one that resumes the same session. Closing the terminal of a resting archon loses nothing. Closing it in a turn fails that wake, and the wake is retried.
- **When the archon changed:** a new prompt, model, harness, limit, or mount needs a new process. The daemon closes the resting terminal at the next wake and resumes the session in a new one.
- **A wake over 100 KiB** goes to a file in the archon's workspace, and the message names the file.

### Turns

Every 2 seconds, the daemon looks whether the turn of a wake is over. The turn is over when Herdr reports that the harness rests and that a turn ended after the wake. The daemon then stores the outcome, the tokens from the transcript, and on claude the cost from the status line. A turn that ends at a usage limit cools the harness down, and the terminal stays open. [[Stall watch#Archons]] describes a turn that hangs.

A daemon that restarts finds the terminal by its label and settles the turn that ran meanwhile.

### Pause and Stop

A paused daemon goes on waking archons and delivering mail, schedules, and alarms. It reads no changed config, so a new or edited archon takes effect after Play. A stopped daemon wakes none, but settles the turns that end. See [[run#Play, Pause, and Stop]].

### Open and watch an archon

The operator can watch the terminal and type in it like in any other. The archon keeps one session for both, so it knows in its next wake what the operator said.

- In the window, the sidebar lists each archon with a terminal, and **Open session** on [[Desktop window#The Archons page]] shows it.
- `egregore archon attach <name>` shows the terminal in the open window when it runs in a Herdr terminal, and otherwise in the current one.

Without an open terminal, both ask the daemon to start one that resumes the session and waits.

### Context

The harness compacts the session when it reaches the archon's `context_limit`. See [[Harnesses#Compaction]].

## Where an archon is defined

| Place | Name of the archon | Who decides what it may do |
|---|---|---|
| `[archons.<name>]` in `~/.config/egregore/config.toml` | `<name>` | The operator |
| `~/.config/egregore/archons/<name>.toml` | `<name>` | The operator |
| `.agents/archons/<name>.toml` in the main checkout of a project from `[projects]` | `<owner>__<repo>__<name>` | The project, within the limits below |

The three places take the same keys. A file has them at its top level:

```toml
#:schema https://raw.githubusercontent.com/xarillian/egregore/main/schemas/archon.schema.json
harness = "claude"
model = "opus"
effort = "high"
prompt_file = "docs.md"

[schedule]
daily_hours = [9]
```

- With `--config <path>`, the machine's folder is `archons/` beside that file.
- Egregore reads only the `.toml` files directly in a folder, so a prompt can be there too. It ignores hidden files. A relative `prompt_file` starts at the folder of the file.
- `docs.toml` of `acme/app` defines the archon `acme__app__docs`. The name is in lower case. Any other character is escaped as `___<code point>-`, so `docs.toml` of `acme/app.js` defines `acme__app___2e-js__docs`. So is a `_` at the start or the end of an owner, repository, or file name, or beside another `_` or escaped character. No two archons of different projects therefore have the same name. The whole name has at most 64 characters, or fewer when the runtime directory of the machine has a long path, because the name is part of a socket path. The error says by how much to shorten it. The names from the other two places have at most 32.
- Use the full name in `[[role_slots]]`, `[agents.<name>]`, and `egregore archon`. The machine config loads with such an entry even when the project has no such file now. `egregore diagnose` then warns.
- Two definitions of one name are an error that names both places.

An archon runs on its `[[role_slots]]` entries, else on its `harness` and `model`, else on each `[harnesses.<name>]` table in turn. `model` needs `harness`.

`egregore config show` prints the file and line behind each value (see [[config]]), and `egregore diagnose` checks each file.

## What a project's archon may reach

Whoever can change a repository can change its archon files. Such an archon therefore stays within its project, unless the machine config approves more:

| Key in the project's file | Without approval |
|---|---|
| `read_only_paths` | Paths inside the checkout, without `..` and after links are resolved. A relative path starts at the checkout. Left out, the archon reads the whole checkout. |
| `prompt_file` | A file inside `.agents/archons/`. No approval widens it. |
| `watch.factory.repos` | The project alone, which is also the default. No approval widens it. |
| `implement_in` | The project alone. No approval widens it. |
| `swarm_grants` | None |

The operator approves host paths and grants for one archon file by its name without `.toml`:

```toml
[projects."acme/app".archons.docs]
read_only_paths = ["~/notes"]
swarm_grants = ["observe"]
```

An approval allows the file to ask. It gives the archon nothing by itself. A file that asks for more than the approval does not load. Each start of the archon checks that the paths of its file still lead to the same places, and refuses to start it when one is gone or is now a link.

Put `.agents/archons/` in the project's `.agents/guardrails`, so that an agent cannot change what an archon is told and may do. `egregore diagnose` fails its `guardrail-coverage` check when the folder exists and the guardrails do not cover it.

These limits cover mounts, events, and grants. The archon still has the network, the shared `memory.db`, the harness sign-in, and the sockets that [[Servitor sandbox#The archon sandbox]] lists. List a project in `[projects]` only when you trust the people who can change its default branch.

## Adding, changing, and removing an archon

A looping daemon reads the archon files again before every pass. [[run#Machine config changes]] describes how it applies them.

An archon that leaves the config is retired. It gets no wakes and no mail, `egregore archon list` leaves it out, and its sockets close at once, with the connections that are open on them. Its terminal closes after a turn in progress, once the operator has no draft in it. The ledger keeps the archon's session and history, and its folder stays. When the archon is defined again, it continues from them, and its schedule starts anew. A daemon that does not run cannot close the terminal, so it stays open until the daemon starts.

A changed schedule moves the next wake. An hour that passed before the change does not wake the archon. A changed prompt, model, or harness takes effect at the next wake, in a new terminal. A changed permission applies at once: a grant that the config withdraws ends for connections that are already open.

[[Desktop window#The Archons page]] adds, changes, and removes archons too.

## Wake, message, and dismiss

The operator wakes an archon, sends it a message, and dismisses its mail from the window.

| Action | When it applies | Undo |
|---|---|---|
| Wake | When the undo time ends. A second wake while one waits changes nothing. | The archon is not woken |
| Message | When the undo time ends. The message goes to the mailbox as the operator's and wakes the archon. | The message is not sent |
| Dismiss | At once, while the item is pending. An item that the archon reads cannot be dismissed. | The item is pending again |

The undo time is `undo_secs` ([[Machine config]]). A daemon that stops in that time drops a wake, and delivers a message after it starts again. Neither can be undone after a restart.

The window also shows when each archon wakes next. The daemon computes it with the rules that decide a wake. The time is unknown while the archon is at `agent_wakes_per_day` and only other agents' messages wait.

## The projects an archon may change

```toml
[archons.herald]
implement_in = ["acme/app", "acme/site"]
open_pull_requests = 3
```

- `implement_in` lists projects from `[projects]` as `owner/repo`. Without it, an archon changes no project. The config fails to load when an entry names an unlisted project or appears twice, or when the archon has `network = "none"`, since it could not push.
- `open_pull_requests` limits how many of the archon's pull requests are open at once. It defaults to 3 and is at least 1.

An archon takes no [[Harness slots|implementation slot]] while it writes code.

## Make a worktree

`egregore worktree create <owner/repo> <branch>` makes a worktree on a new branch from the default branch and prints its path. The daemon does the work, through the `WorktreeDesk` on the archon's board socket. The archon's name comes from the socket, so an archon cannot ask in the name of another one. No other agent has the desk.

The daemon refuses these requests, and leaves nothing behind:

- A project that `implement_in` does not list.
- A branch that exists in the checkout or on `origin`, that a pull request already used, or that git does not accept as a name.
- A branch that starts with `egregore/issue-`, which names the branches of issues.

The worktree goes to `archons/<name>/worktrees/<owner>__<repo>/<branch>`, with each `/` of the branch as `-`. The daemon writes a [[Fingerprints|fingerprint]] into it and records the branch, the archon, the path, and the fingerprint in the ledger's `archon_worktrees` table.

A running sandbox cannot gain a mount, so the new worktree is read-only at first. The archon ends its turn. An alarm from the daemon wakes it at once, without `settle_secs` and outside `agent_wakes_per_day`. The changed mounts make the daemon start a new terminal, which resumes the same harness session.

An archon builds in the `target` directory of its own worktree.

## Open a pull request

The archon runs `egregore pr open` from the worktree. An archon has no `stop` hook, so it runs `egregore verify` first by itself. The body must name a tracked issue, such as `Closes #12`, or `egregore pr open` refuses it. egregore adds a line that names the archon.

`egregore pr open` refuses a branch that the daemon did not make a worktree for, such as a second branch in one worktree, because no work on it would reach the archon. For any other branch, the daemon first asks the forge which of the archon's recorded branches have an open pull request. At the limit, `egregore pr open` refuses, and names the limit, the setting, and each open pull request. The archon can still push to those.

[[CI repair|CI]], [[triage review|review triage]], and the [[Merge queue]] treat the pull request as they treat any other. If an archon opens a pull request another way and it names no tracked issue, review triage holds it for the maintainer.

## Work on an open pull request

The daemon decides who owns a pull request from its repository and head branch, as `archon_worktrees` records them. The marker in the body plays no part, so a copied or lost marker changes nothing. A pull request from a fork never belongs to an archon.

A failed CI run, a review triage verdict, a change that review triage sent back, a comment, a conflict, a branch update, and a change under a [[Stacked pull requests|stacked pull request]] each become one item in the archon's mailbox. The item wakes the archon after its `settle_secs`. The daemon starts or messages no servitor for the branch.

- **Mentions:** a reply in which the operator [[Divining bridges#Mentions|mentions]] the pull request, such as `@pr-12`, becomes an item at once, even while other work is unfinished.
- **One item at a time:** while the archon has an unfinished item on a pull request, other work on that pull request waits for a later pass.
- **After a turn:** a completed turn closes its pull request items. If CI still fails on the head, the daemon queues the next repair, up to `[ci] max_repair_attempts`. A change that review triage sent back goes to the archon once per head, up to the same limit over all heads of the pull request. A failed turn keeps its items for the retry. When the retries run out, the items wake the archon again after `reoffer_after_secs`.
- **A turn that the daemon cannot settle:** when, for example, `egregore.db` refuses a write, the daemon logs a fault that names the archon, and settles the other turns. It tries the archon's turn again every 2 seconds.
- **Conflicts:** the daemon first writes the default branch's guarded files into the worktree, as [[Servitor sandbox#Merging the default branch]] describes. It waits while the archon is in a turn, or while the operator has a draft in its terminal. If the sandbox lacks a mount that the merge needs, the daemon closes the archon's terminal, and hands over the conflict on the next pass.
- **An archon that may not change the project any more:** when the archon leaves the config, or the project leaves its `implement_in`, the work waits with the condition `barred_archon` until the operator restores the setting or finishes the pull request. No servitor takes over.

## Clean-up

After the pull request is merged or closed, the daemon closes the archon's terminal, removes the worktree and its branch, and forgets the ledger row. It waits while the archon is in a turn, or while the operator has a draft in its terminal, and it keeps a worktree with uncommitted changes.

## Limits

- The limit on open pull requests covers `egregore pr open`. An archon that opens one with the forge's own command line tool gets past it, and so can two `egregore pr open` calls at the same moment. Such a pull request still counts, and work on it still reaches the archon, when its branch is one that the daemon made a worktree for.
- Each archon with a terminal keeps its harness in memory, also while it rests. Close the terminal to free the memory.
- A worktree without a pull request stays until the operator removes it.
- An archon can make a worktree by hand in its own `workspace`, since the `.git` of an allowed project is writable. The sandbox does not protect guarded files there, but review triage holds a change to one. No work on the branch reaches the archon. If the pull request's issue passes `[pickup]`, a failed CI run waits with the condition `checked_out_elsewhere` while that worktree is on the branch, and goes to a servitor after that.

## See also

- [[Aeon]]
- [[Servitor sandbox]]
- [[Fingerprints]]
- [[file and open]]
- [[Capabilities and IPC]]
- [[SQLite ledger]]
