---
summary: The optional stage where a spec agent writes a spec into the issue before implementation starts.
tags: [egregore/workflows]
---
# Spec stage

A project opts in with `[spec] enabled = true` in its manifest. Without the table, or with `enabled = false`, dispatch launches implementing agents as before.

1. Dispatch claims a ready issue and launches a spec agent in the issue's worktree, labelled `egregore.stage=spec`. The spec agent reads the issue and the code, and writes no code.
2. The spec agent runs `egregore spec submit`. The spec goes into the issue description, so the maintainer reads it where the issue lives. On GitHub and GitLab it sits in a `<details><summary>Spec</summary>` block, and on Linear in a `+++ Spec` block. Submitting again rewrites that section and leaves the rest of the description as it was. Both forms start with a line that ends issue triage's `## Open` section, so the spec never reads as open questions.
3. Once the spec agent goes idle or done, the spec handover reconciler closes its terminal and launches an implementing agent in the same worktree, labelled `egregore.stage=implement`. Its kickoff prompt carries the issue title and the description as the tracker holds it, Spec section included. The handover's effect key names the claim episode, so each episode hands over once, across daemon restarts too.

When `[demiurge]` is configured, spec hand-over gates on a demiurge review before launching the implementing agent. See [[Demiurge]].

An agent that cannot write a spec runs `egregore spec submit --blocked` instead, which sends the issue back to the maintainer. A spec agent that stops without doing either is a stall. See [[Stall watch]].

## See also

- [[spec submit]]
- [[Demiurge]]
- [[Spec review gate]]
- [[Stall watch]]
- [[Project manifest]]
