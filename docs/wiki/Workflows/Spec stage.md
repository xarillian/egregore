---
summary: The optional stage where a spec agent saves a spec in egregore.db before implementation starts.
tags: [egregore/workflows]
---
# Spec stage

A project opts in with `[spec] enabled = true` in its manifest. Without the table, or with `enabled = false`, dispatch launches implementing agents directly.

1. Dispatch claims a ready issue and launches a spec agent in the issue's worktree, labeled `egregore.stage=spec`. The spec agent reads the issue and the code, and writes no code.
2. The spec agent runs `egregore spec submit <issue> --file <path>`. The command stores the spec body as a versioned row in the `divining` `specs` table inside `egregore.db` (keyed by repository, issue, claim episode, and revision) and leaves the issue description untouched.
3. The aeon, the operator, or both approve or deny the spec, as `[spec] approval` says. A denied spec goes back to its spec agent with the reason, for a new revision. See [[Spec review gate]].
4. Once the spec is approved and the spec agent is idle or done, the spec handover reconciler closes its terminal and launches an implementing agent in the same worktree, labeled `egregore.stage=implement` and carrying the spec agent's [[Fingerprints|fingerprint]]. It waits while the issue has no stored fingerprint or another live agent carries it. The kickoff prompt includes the latest spec body from `egregore.db` in a `## Spec` section ahead of the issue description. The handover's effect key names the claim episode, so each episode hands over once across daemon restarts.

## What a spec holds

The spec agent reads the project's design documents before it designs the change. The spec keeps to that design and covers everything the issue's purpose needs. It lays out a concrete implementation pathway for the implementing agent:

- A file tree holding the files the change touches and any related files important to it, with a line for each file naming the functions, types, or tests involved.
- The steps in order.
- The tests that prove the behavior.
- What the spec adds beyond the acceptance criteria, and why the issue's purpose or the project's design needs each addition.
- Any risks.

Both the spec prompt and the implementing agent's kickoff prompt state that the file tree is a starting point, and that the implementing agent reads beyond it when the work needs it. The issue is done when it meets its acceptance criteria and has the additions that the approved spec names. The implementing agent builds each addition, or lists it in the pull request description with the reason that it left it out. An issue counts as [[Already-solved issues|already solved]] only when the default branch has the additions too.

## Reviewing and revising specs

An implementing agent starts only on an approved spec, and a spec has no time limit. By default, the aeon rules on it with `egregore spec review`, or sends it to the operator with `egregore divine post --spec`. With `[spec] approval = "both"`, a spec that the aeon approves goes to the operator too. With `"operator"`, or without an `[aeon]` table, every spec goes straight to the operator. See [[Spec review gate]].

The operator rules on a spec from `Panel::Board` in the [[Daemon interface]]. Pressing `e` there fetches the spec body over `FeedViewer::getSpec`, opens a temporary file in `$EDITOR`, and saves the edited revision through `FeedViewer::reviseSpec`, which approves it.

An agent that cannot write a spec runs `egregore spec submit --blocked` instead, which sends the issue back to the maintainer. A spec agent that stops without doing either is a stall. The daemon resumes its session, and an implementing agent that stalls goes on from the approved spec without a new spec agent. See [[Stall watch#After a stop]].

## See also

- [[spec submit]]
- [[divining]]
- [[Aeon]]
- [[Spec review gate]]
- [[Stall watch]]
- [[Project manifest]]
