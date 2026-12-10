---
summary: Definitions of the terms this specification uses, each linked to the note that explains it.
tags: [egregore/reference]
---
# Glossary

## Agent

A coding agent that the daemon launches in a Herdr terminal. Also called a servitor. See [[Agent terminals and Herdr]] and [[Demiurge]].

## Claim episode

One stretch during which the daemon holds an issue. A reopened and reclaimed issue starts a new episode, so records keyed by episode do not carry over. See [[Daemon pass]].

## Chorus

The maintainer's local inference runtime, in two repositories: `chorus-llm` (C++, shipped) and `chorus-rust` (the Rust rewrite). See [[Chorus]].

## Classifier

A YAML rubric in `.agents/classifiers/issues/` or `.agents/classifiers/review/` that a [[#Decision model]] scores. See [[triage issue]] and [[triage review]].

## Classifier backend

What judges the classifiers: `jev`, `harness`, `local`, or `none`, set by `[classifier] backend`. See [[Project manifest]].

## chorus-decide

The program that loads a local model file and answers one decision request. It runs on Chorus. See [[Local decision models]] and [[Chorus]].

## Decision model

The model that scores classifiers and lints. It is [[Jev]] or a local model. See [[Local decision models]].

## Default branch

The branch pull requests target. Triage reads rules, classifiers, lints, and guardrails from it, so a pull request cannot change how it is judged.

## Demiurge

The one long-lived agent that sits between the maintainer and the servitors. See [[Demiurge]].

## Factory pull request

A pull request whose head branch has a managed worktree, so an agent of the factory owns it. See [[Merge queue]].

## Fingerprint

The name of one issue's work, such as `dmstplch-3f9a2c`, minted at its first launch and stored in the ledger. Its agents, worktree, and pull request carry it, and the daemon sends work only to the agent that carries it. See [[Fingerprints]].

## Floor

The least probability that the passing choices of a classifier or lint must sum to. `[review] min_probability` and `[lint] min_probability` set it, and a classifier file may set its own. See [[Project manifest]].

## Guardrails

The paths in `.agents/guardrails` that an agent may not edit, enforced by the `guard` hook. A pull request that edits one is held. `.agents/protected` lists paths whose changes always hold review triage. See [[hook]].

## Harness

The agent program the daemon starts, such as `claude`, `antigravity`, or `pi`. Each has slots and cooldowns. See [[Harnesses]] and [[Harness slots]].

## Herdr and `hc`

The terminal workspace that agents run in, and its command-line client. The daemon uses `hc send` to message agents. See [[Herdr]].

## External systems

The services Egregore talks to. See [[External systems]].

## Hold

A reason review triage keeps a pull request from merging on its own. See [[triage review]].

## Jev

TypeSafe's classifier model and the default decision model. See [[Jev]].

## Ledger

The SQLite database of runs, verdicts, and daemon effects. See [[SQLite ledger]].

## Lint

A rubric a decision model judges against an agent's diff. Lints advise and never hold a pull request. See [[Decision-model lints]].

## Maintainer

The repository owner. Only the maintainer skips issue triage or signs off a pull request.

## Manifest

A repository's `.agents/egregore.toml`. See [[Project manifest]].

## oneironautics

The separate memory binary and its `memory` command. See [[oneironautics]].

## Open section

The `## Open` section of an issue, which lists open questions. Issue triage requires it to be empty. See [[triage issue]].

## Reconciler

A pure function in a daemon pass that returns the effects to apply. See [[Daemon pass]].

## Servitor

See [[#Agent]].

## Slot

A unit of a harness's capacity. An agent that is working holds one. See [[Harness slots]].

## Snag

A recorded tool failure, stale document, or workflow friction. See [[Self-repair loops]].

## Stage

What an agent does for an issue: `spec`, `implement`, or `repair`. See [[Agent terminals and Herdr]].

## System One

TypeSafe's class of models that return typed answers and probabilities instead of text. See [[Jev]].

## Triage

Judging an issue before work starts ([[triage issue]]) or a pull request before it merges ([[triage review]]).

## Verdict

The result of review triage, posted as the `Review triage` commit status. See [[triage review]].

## Worktree

A git worktree the daemon creates for one issue or pull request. See [[Daemon pass]].
