---
summary: Definitions of the terms this specification uses, each linked to the note that explains it.
tags: [egregore/reference]
---
# Glossary

## Agent

A coding agent that the daemon launches in a Herdr terminal. Also called a servitor. See [[Agent terminals and Herdr]] and [[Aeon]].

## Aeon

The one long-lived agent that sits between the operator and the servitors. See [[Aeon]].

## Board

The `divining` message board holding threads, nested replies, structured attachments (`poll`, `file_request`, `spec_draft`, `note`), and verdicts. Replaces legacy decision, approval, and spec-review queues. See [[divining]] and [[board]].

## Capability

An attenuated Cap'n Proto object interface granting a caller only the operations its role requires. See [[Capabilities and IPC]].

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

The model that scores classifiers and lints (`Jev` or a local `chorus-decide` model). Only classifier and lint scoring keeps the term "decision model"; messaging uses board terminology. See [[Local decision models]].

## Divining

The top-level pillar owning the message board, ranked feed, specs, attention log, `thread_search` FTS5 index, and external bridges in `egregore.db`. See [[divining]].

## Dreaming

The `oneironautics` pipeline that pulls `divining` attention events over Cap'n Proto RPC, computes salience signals across five dimensions, and submits damped `RankWeights` proposals. See [[Dreaming and salience]].

## Factory

The top-level pillar owning trackers, forges, classifiers, dependency graphs, durable factory tables in `egregore.db`, and issue, spec, PR, and merge-queue workflows. See [[Workspace and distribution]].

## Default branch

The branch pull requests target. Triage reads rules, classifiers, lints, and guardrails from it, so a pull request cannot change how it is judged.

## Aeon

The one long-lived agent that sits between the operator and the servitors. See [[Aeon]].

## Factory pull request

A pull request whose head branch has a managed worktree, so an agent of the factory owns it. See [[Merge queue]].

## Fingerprint

The name of one issue's work, such as `dmstplch-3f9a2c`, minted at its first launch and stored in the ledger. Its agents, worktree, and pull request carry it, and the daemon sends work only to the agent that carries it. See [[Fingerprints]].

## Floor

The least probability that the passing choices of a classifier or lint must sum to. `[review] min_probability` and `[lint] min_probability` set it, and a classifier file may set its own. See [[Project manifest]].

## Guardrails

The paths in `.agents/guardrails` that an agent may not edit. The [[Servitor sandbox]] mounts them read-only, and the `guard` hook refuses edits to them. A servitor changes one through a `file_request` that the operator approves, and the daemon writes the approved content. A pull request that edits one is held. `.agents/protected` lists paths whose changes always hold review triage. See [[hook]].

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

The 14 durable factory tables stored in `$XDG_DATA_HOME/egregore/egregore.db` alongside `divining`. Pure-RAM runtime state lives in `swarm` daemon memory instead. See [[SQLite ledger]].

## Lint

A rubric a decision model judges against an agent's diff. Lints advise and never hold a pull request. See [[Decision-model lints]].

## Maintainer

The repository owner. Only the maintainer skips issue triage or signs off a pull request.

## Manifest

A repository's `.agents/egregore.toml`. See [[Project manifest]].

## Note

A dated, non-binding statement saved by `memory note` in `memory.db` citing one or more source transcript events. Replaces the retired `facts` model. See [[Notes and pins]].

## oneironautics

The standalone memory binary and its `memory` command. See [[oneironautics]].

## Operator

The person running egregore. The operator answers board threads, approves file requests and spec drafts, and talks to the aeon. On the board, the operator posts under their login (`$USER`) with the `operator` role.

## Pillar

One of the top-level architectural directories whose dependencies `cargo xtask pillar-dag` checks. See [[Workspace and distribution]].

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

## Swarm

The top-level pillar owning generic agent, slot, mailbox, Herdr, worktree, Strata, secret broker, and `LogStream` orchestration with zero SQLite tables. See [[Workspace and distribution]].

## System One

TypeSafe's class of models that return typed answers and probabilities instead of text. See [[Jev]].

## Triage

Judging an issue before work starts ([[triage issue]]) or a pull request before it merges ([[triage review]]).

## Verdict

The result of review triage, posted as the `Review triage` commit status. See [[triage review]].

## websearch

The `egregore_fulltext::websearch` function (and SQL function in `memory query`) that converts web-search query syntax (`"phrase"`, `or`, `-word`, `word*`) into safe SQLite FTS5 `MATCH` expressions. See [[divining]] and [[Search and recall]].

## Worktree

A git worktree the daemon creates for one issue or pull request. See [[Daemon pass]].
