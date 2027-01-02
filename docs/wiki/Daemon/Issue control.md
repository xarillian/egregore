---
summary: How the operator starts, pauses, holds, and queues a single issue, and how each action is undone.
tags: [egregore/daemon]
---
# Issue control

The operator can act on one issue without changing the [[Queue filter]] or the state of the whole daemon. The buttons are in the [[Desktop window]], and a mod calls the same functions. The operator's choices are rows in `egregore.db`, so they last over a restart. Each pass reads them with the rest of the world, and the [[Daemon reconcilers|reconcilers]] and the [[Work state]] follow them.

## The actions

| Action | Taken while | Effect | Applies |
|---|---|---|---|
| Start | The issue is `queued` or outside the queue | The issue goes ahead of the others in the queue. An issue outside the queue joins it | When the undo time ends |
| Pause | An agent works on the issue, or its spec waits for a verdict | Asks each working agent of the issue to stop after its step. While the daemon is paused or stopped, it looks every few seconds for an agent that missed the message, and otherwise at the end of each pass. No agent is launched or messaged for the issue, a reviewer included (see [[Adversarial review#Pause and stop]]). Its pull request can still merge | At once |
| Resume | The issue is paused | Tells each agent that was asked to stop to continue | When the undo time ends |
| Hold | The issue is at any step before `merged` | Its pull request does not merge and gets no branch update. It leaves the [[Merge queue]] without blocking those behind it | At once |
| Release | The operator holds the issue | Takes the hold off | At once, but nothing merges before the undo time ends |
| Add to the queue | The queue does not list the issue, and it is open in the tracker | The queue lists the issue, whatever the filter says | At once, but nothing triages, moves, or launches it before the undo time ends |
| Remove from the queue | The issue is `queued` or outside the queue, such as one that issue triage moved to the backlog | The queue leaves the issue out, whatever the filter says. A start that no agent took is dropped | At once |
| Bring back | The operator removed the issue and has not started it since | The filter decides about the issue again. The call covers every removed issue of a project | At once, with the same wait as an added issue |

The daemon refuses any other combination and says why, such as "egregore already started this issue. Pause it instead." `WorkIssue.actions` lists what it takes for an issue now.

An archon that works on the issue does not count as its agent. When no other agent works on the issue, the daemon refuses Pause, and it never asks the archon to stop. While an issue is paused, the archon gets no mail about its pull request.

The rules are in `crates/factory/rules/src/issue_control.rs`, and the choices in `ports/issue_choice.rs`.

## Undo

The daemon does nothing irreversible because of a change that can still be undone. The undo time is `undo_secs` in the [[Machine config]].

- **One change for each issue:** only the last change of an issue can be undone. A new action applies a start or a resume that still waits, and takes its place. A second start or resume replaces the first without applying it, so an undo takes back both.
- **While a pass runs:** the executor reads the choices again before each effect, and once more right before it starts an agent. It drops a launch, a message, a stop or a question of the [[Stall watch]], a merge, or a move that they no longer allow, and a triage verdict when the operator chose something about the issue while the model judged it.
- **A normal stop:** the daemon applies every change that waits, as it does with [[divining#Held answers|held answers]].
- **After a crash:** the next daemon marks what waited as not applied. The undo bar shows it with **Send again** and **Discard**. What had applied stays.

## What a start skips

A start waits for [[triage issue|issue triage]] and for a free [[Harness slots|slot]]. The operator can skip either one.

- **Skip triage** starts the issue at any stage before a claim. The daemon refuses each start of an issue at a later stage. It also skips the checks in place of triage: a Ready marker that someone other than the maintainer set, an open question of triage, and a verdict that sent the issue back.
- **Skip slots** starts the issue although its harness, its role, or its project has as many agents as the config allows. When the project has the [[Spec stage]], it also covers the agent that implements the spec, and nothing after that. The harness can then run over its limit and reach a rate limit. A limit of 0 turns a harness or an entry of a role off for that hour, and no start goes past it.

No start skips an open blocker, a red default branch, a cooldown, or the [[Usage optimization#At the shared memory limit|shared memory limit]].

A start counts once, for the claim that takes it. When the issue later comes back to the queue, it waits like any other. While the daemon is paused or stopped, a start waits for Play with the condition `starts_on_play`.

## Trackers

Every action works on all four trackers. None of them works on a pull request without an issue. [[Pull request control]] has the two actions on a held pull request, which need no issue.

An issue that the operator adds or starts can be at no stage, or under-specified. Once the undo time ends, a pass moves it to the triage stage, once for each time that the operator adds it. Triage then judges it as usual, and what triage sends back stays back.

| Tracker | Move to the triage stage | Who triages | A start that skips triage |
|---|---|---|---|
| GitHub | The status Todo, without `egregore:under-specified` | The daemon, in the queue | Claims the issue from any earlier status |
| Forgejo | The stage in `egregore.db` | The daemon, in the queue | Claims the issue from any earlier stage |
| GitLab | The label `egregore:triage` | CI, on the label | Claims the issue and removes every other stage label |
| Linear | The state in `triage_state` | CI | Claims the issue from any earlier state |

On GitLab and Linear, a start that does not skip triage waits until CI marks the issue ready, and its condition says so.

## Find an issue to add

`outsideQueue` returns at most 40 open issues that the queue does not list and whose key and title contain every word of the query. Those that the operator removed come first. The issues come from the `issues` table, so they are as fresh as the last pass. Before the daemon adds or starts an issue outside the queue, it asks the tracker whether the issue is open.

## Forgetting a choice

The daemon forgets its choices about an issue once the ledger has the issue as closed and no pull request of the issue as open. A hold therefore keeps an open pull request from merging after its issue closed.

## See also

- [[Pull request control]]
- [[Work state]]
- [[Harness slots]]
- [[Merge queue]]
- [[Desktop window]]
- [[Capabilities and IPC]]
- [[run]]
