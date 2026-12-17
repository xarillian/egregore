---
summary: The optional stage where a spec agent writes a spec into a gitignored worktree file before implementation starts.
tags: [egregore/workflows]
---
# Spec stage

A project opts in with `[spec] enabled = true` in its manifest. Without the table, or with `enabled = false`, dispatch launches implementing agents as before.

1. Dispatch claims a ready issue and launches a spec agent in the issue's worktree, labelled `egregore.stage=spec`. The spec agent reads the issue and the code, and writes no code.
2. The spec agent runs `egregore spec submit`. The command writes the spec to a Markdown file inside the issue's worktree and leaves the issue description untouched. The spec agent's prompt names that worktree directory.
3. Once the spec agent goes idle or done, the spec handover reconciler closes its terminal and launches an implementing agent in the same worktree, labelled `egregore.stage=implement` and carrying the spec agent's [[Fingerprints|fingerprint]]. It waits while the issue has no stored fingerprint or another live agent carries it. Its kickoff prompt carries the spec from the worktree file in a `## Spec` section that names the worktree file path ahead of the issue description. The handover's effect key names the claim episode, so each episode hands over once, across daemon restarts too.

## What a spec holds

A spec lays out a concrete implementation pathway for the implementing agent:

- A file tree holding the files the change touches and any related files the spec agent judges important to it, with a line for each file stating why it is there and naming the functions, types, or tests involved.
- The steps in order.
- The tests that prove the behavior.
- Any risks.

Both the spec prompt and the implementing agent's kickoff prompt state that the file tree is a starting point, and that the implementing agent reads beyond it when the work needs it. The issue's acceptance criteria remain the source of truth for done.

## Where the spec goes

`egregore spec submit` writes the spec to a Markdown file in `<worktree>/<spec.dir>`, where `[spec] dir` defaults to `.agents/specs`. The file is named `<YYYY-MM-DD>-<issue key lowercased>-<slug of the issue title>.md`, such as `2026-12-10-vcm-435-count-a-texts-characters.md`, with the date of the first submission. Submitting again, or a demiurge revision, rewrites the issue's existing file instead of adding another.

The spec file is never committed and goes away when the daemon removes the worktree. When git in the worktree does not already ignore the written file, `egregore spec submit` appends `/<dir>/` to `<git-common-dir>/info/exclude` so `git status` stays clean and `run_stop` hashes do not change.

Any spec section already sitting in an old issue description stays there untouched, and egregore no longer reads it.

When `[demiurge]` is configured, spec hand-over gates on a demiurge review before launching the implementing agent. The daemon interface's spec review entry opens and edits the worktree file directly. See [[Demiurge]].

An agent that cannot write a spec runs `egregore spec submit --blocked` instead, which sends the issue back to the maintainer. A spec agent that stops without doing either is a stall. See [[Stall watch]].

## See also

- [[spec submit]]
- [[Demiurge]]
- [[Spec review gate]]
- [[Stall watch]]
- [[Project manifest]]
