---
summary: The optional stage where a spec agent saves a spec in egregore.db before implementation starts.
tags: [egregore/workflows]
---
# Spec stage

A project opts in with `[spec] enabled = true` in its manifest. Without the table, or with `enabled = false`, dispatch launches implementing agents directly.

1. Dispatch claims a ready issue and launches a spec agent in the issue's worktree, labeled `egregore.stage=spec`. The spec agent reads the issue and the code, and writes no code.
2. The spec agent runs `egregore spec submit <issue> --file <path>`. The command stores the spec body as a versioned row in the `divining` `specs` table inside `egregore.db` (keyed by repository, issue, claim episode, and revision), posts a `spec_draft` thread on the project's board, and leaves the issue description untouched.
3. Once the spec agent goes idle or done, the spec handover reconciler closes its terminal and launches an implementing agent in the same worktree, labeled `egregore.stage=implement` and carrying the spec agent's [[Fingerprints|fingerprint]]. It waits while the issue has no stored fingerprint or another live agent carries it. The kickoff prompt includes the latest spec body from `egregore.db` in a `## Spec` section ahead of the issue description. The handover's effect key names the claim episode, so each episode hands over once across daemon restarts.

## What a spec holds

A spec lays out a concrete implementation pathway for the implementing agent:

- A file tree holding the files the change touches and any related files important to it, with a line for each file naming the functions, types, or tests involved.
- The steps in order.
- The tests that prove the behavior.
- Any risks.

Both the spec prompt and the implementing agent's kickoff prompt state that the file tree is a starting point, and that the implementing agent reads beyond it when the work needs it. The issue's acceptance criteria remain the source of truth for done.

## Reviewing and revising specs

When `[aeon]` is configured, spec hand-over gates on review before launching the implementing agent. The aeon runs `egregore spec review <issue> --approve` or `--revise <file>`, or the maintainer reviews the `spec_draft` attachment in `Panel::Board` inside the [[Daemon interface]]. Pressing `e` fetches the spec body over `FeedViewer::getSpec`, opens a temporary file in `$EDITOR`, and saves the updated revision back via `FeedViewer::reviseSpec`. See [[Spec review gate]].

An agent that cannot write a spec runs `egregore spec submit --blocked` instead, which sends the issue back to the maintainer. A spec agent that stops without doing either is a stall. See [[Stall watch]].

## See also

- [[spec submit]]
- [[divining]]
- [[Aeon]]
- [[Spec review gate]]
- [[Stall watch]]
- [[Project manifest]]
