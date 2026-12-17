---
summary: The optional stage where a spec agent writes a spec into the issue before implementation starts.
tags: [egregore/workflows]
---
# Spec stage

A project opts in with `[spec] enabled = true` in its manifest. Without the table, or with `enabled = false`, dispatch launches implementing agents as before.

1. Dispatch claims a ready issue and launches a spec agent in the issue's worktree, labelled `egregore.stage=spec`. The spec agent reads the issue and the code, and writes no code.
2. The spec agent runs `egregore spec submit`. Where the spec goes depends on `[spec] destination` (see below). The spec agent's prompt says where its spec will land.
3. Once the spec agent goes idle or done, the spec handover reconciler closes its terminal and launches an implementing agent in the same worktree, labelled `egregore.stage=implement` and carrying the spec agent's [[Fingerprints|fingerprint]]. It waits while the issue has no stored fingerprint or another live agent carries it. Its kickoff prompt carries the issue title and the description as the tracker holds it, Spec section included. When the description holds no spec because the spec went to a file, the prompt carries the file's text in a `## Spec` section ahead of the description. The handover's effect key names the claim episode, so each episode hands over once, across daemon restarts too.

## What a spec holds

A spec lays out a concrete implementation pathway for the implementing agent:

- A file tree holding the files the change touches and any related files the spec agent judges important to it, with a line for each file stating why it is there and naming the functions, types, or tests involved.
- The steps in order.
- The tests that prove the behavior.
- Any risks.

Both the spec prompt and the implementing agent's kickoff prompt state that the file tree is a starting point, and that the implementing agent reads beyond it when the work needs it. The issue's acceptance criteria remain the source of truth for done.

## Where the spec goes

`[spec] destination` picks the home of the spec, per project:

- `"issue"` (the default) writes the spec into the issue description, so the maintainer reads it where the issue lives. On GitHub and GitLab it sits in a `<details><summary>Spec</summary>` block, and on Linear in a `+++ Spec` block. Submitting again rewrites that section and leaves the rest of the description as it was. Both forms start with a line that ends issue triage's `## Open` section, so the spec never reads as open questions.
- `"file"` writes the spec only to a Markdown file and leaves the issue description alone. The file goes in `dir`, relative to the project's *main* checkout: the repository the spec agent's worktree belongs to, found through git's common dir, never the worktree itself. Egregore leaves the file uncommitted. It is named `<YYYY-MM-DD>-<issue key lowercased>-<slug of the issue title>.md`, such as `2026-12-10-vcm-435-count-a-texts-characters.md`, with the date of the first submission. Submitting again, or a demiurge revision, rewrites the issue's existing file instead of adding another.
- `"both"` writes the file and the issue section.

Everything after submission works in every mode. The ledger's submission record and the stall watch do not care where the spec went. The kickoff prompt of the implementing agent carries the spec from the issue, or from the file when the issue has none. `egregore spec review --approve` reads the spec from whichever holds it, and `--revise` replaces it in each place the destination writes. `egregore diagnose` reports the setting, and a manifest with an unknown destination, or a `file` or `both` destination without a relative `dir` that stays inside the checkout, fails to load.

When `[demiurge]` is configured, spec hand-over gates on a demiurge review before launching the implementing agent. See [[Demiurge]].

An agent that cannot write a spec runs `egregore spec submit --blocked` instead, which sends the issue back to the maintainer. A spec agent that stops without doing either is a stall. See [[Stall watch]].

## See also

- [[spec submit]]
- [[Demiurge]]
- [[Spec review gate]]
- [[Stall watch]]
- [[Project manifest]]
