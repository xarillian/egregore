---
summary: Definitions of the terms this specification uses, each linked to the note that explains it.
tags: [egregore/reference]
---
# Glossary

## Agent

A coding agent that the daemon launches in a Herdr terminal. Also called a servitor. See [[Agent terminals and Herdr]] and [[Aeon]].

## Aeon

The operator-facing orchestrator and head of the swarm, working alongside any configured [[#Archon|archons]] and supervising coding [[#Servitor|servitors]]. Built in as a resident long-lived agent under `[aeon]`. See [[Aeon]].

## Archon

A long-lived persistent agent supervised by `swarm` that tends a domain, such as a repository, schedule, or inbox, working alongside the [[#Aeon|aeon]]. Defined under `[archons.<name>]` in [[Machine config]], in `~/.config/egregore/archons/`, or in the `.agents/archons/` of a project, and managed with `egregore archon`. It wakes for an answer on a thread it started, for a [[Divining bridges#Mentions|mention]] by the operator, for work on its pull requests, and for its watches and alarms. It can open pull requests in the projects that `implement_in` lists. See [[Archons]], [[Usage optimization#Agent wake limit]], [[Capabilities and IPC]], and [[Servitor sandbox]].

## Board

The `divining` message board, which holds what needs the operator: approvals servitors ask for, decisions the aeon raises, and specs it sends to them. See [[divining]] and [[divine]].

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

The subsystem owning the message board, ranked feed, specs, attention log, `thread_search` FTS5 index, and external bridges in `egregore.db`. See [[divining]].

## Dream

One pass over the logged sessions that no earlier dream covered, opened and closed with `oneironautics dream`. Only a dream writes notes. See [[Dreams and notes]].

## Factory

The subsystem owning trackers, forges, classifiers, dependency graphs, durable factory tables in `egregore.db`, and issue, spec, PR, and merge-queue workflows. See [[Workspace and distribution]].

## Default branch

The branch pull requests target. Triage reads rules, classifiers, lints, and guardrails from it, so a pull request cannot change how it is judged.

## Factory pull request

A pull request whose head branch has a managed worktree or one that an [[#Archon|archon]] owns, so an agent of the factory owns it. Dispatch also counts one with a stored fingerprint, and one that needs a repair an agent may take. See [[Merge queue]] and [[Work state#Steps]].

## Fingerprint

The name of one issue's work, such as `dmstplch-3f9a2c`, minted at its first launch and stored in the ledger. Its agents, worktree, and pull request carry it, and the daemon sends work only to the agent that carries it. See [[Fingerprints]].

## Floor

The least probability that the passing choices of a rule must sum to for the rule to pass. It is the lowest `at_least` with the result `pass` in the rule's `thresholds`, which give each summed probability a result. `[triage] thresholds`, `[review] thresholds`, and `[lint] thresholds` set them, and a rule file may have its own list. See [[Project manifest]].

## Guardrails

The paths in `.agents/guardrails` that an agent may not edit. The [[Servitor sandbox]] mounts them read-only, and the `guard` hook refuses edits to them. A servitor changes one through a `file_request` that the operator approves, and the daemon writes the approved content. A pull request that edits one is held. `.agents/protected` lists paths whose changes always hold review triage. See [[hook]].

## Harness

The agent program the daemon starts, such as `claude`, `antigravity`, or `pi`. Each has slots and cooldowns. See [[Harnesses]] and [[Harness slots]].

## Herdr and `hc`

The terminal workspace that agents run in, and its command-line client. The daemon uses `hc send` to message agents. See [[Herdr]].

## External systems

The services Egregore talks to. See [[External systems]].

## Hold

What keeps a pull request from merging: a reason that review triage gives, or the operator's own hold on its issue. See [[triage review]] and [[Issue control]].

## Jev

TypeSafe's classifier model and the default decision model. See [[Jev]].

## Ledger

The factory tables stored in `$XDG_DATA_HOME/egregore/egregore.db` alongside `divining`, including the state of every agent run and pull request. `swarm`'s working state lives in daemon memory instead. See [[SQLite ledger]].

## Lint

A rubric a decision model judges against a change's diff. Lints advise before a pull request opens and post the `Lints` status in CI. See [[Decision-model lints]].

## Maintainer

The person that `[tracker] maintainer` names. Only the maintainer skips issue triage or signs off a pull request.

## Manifest

A repository's `.agents/egregore.toml`. See [[Project manifest]].

## Note

A statement that a dream saves in `memory.db` with `oneironautics dream note`, citing one or more transcript events. See [[Dreams and notes]].

## oneironautics

The standalone memory binary, which logs agent sessions and searches them. See [[oneironautics]].

## Operator

The person running egregore. The operator answers board threads, approves file requests and spec drafts, and talks to the aeon. On the board, the operator posts under their login (`$USER`) with the `operator` role.

## Open section

The `## Open` section of an issue, which lists open questions. Issue triage requires it to be empty. See [[triage issue]].

## Play, Pause, and Stop

The daemon's three states. In Play it works. In Pause it changes nothing. Stop does everything Pause does and asks each working servitor to end its turn. See [[run#Play, Pause, and Stop]].

## Reconciler

A pure function in a daemon pass that returns the effects to apply. See [[Daemon pass]].

## Servitor

See [[#Agent]].

## Slot

A unit of a harness's capacity. An agent that is working holds one. See [[Harness slots]].

## Snag

A recorded tool failure, stale document, or workflow friction. See [[Self-repair loops]].

## Stage

What an agent does for an issue: `spec`, `implement`, `review`, or `repair`. See [[Agent terminals and Herdr]].

## Subsystem

One of the nine groups of crates whose dependencies `cargo xtask crate-boundaries` checks. See [[Workspace and distribution]].

## Swarm

The subsystem owning generic agent, slot, archon wake routing, durable archon tables in `egregore.db`, Herdr, worktree, Strata, secret broker, and `LogStream` orchestration. See [[Workspace and distribution]].

## System One

TypeSafe's class of models that return typed answers and probabilities instead of text. See [[Jev]].

## Triage

Judging an issue before work starts ([[triage issue]]) or a pull request before it merges ([[triage review]]).

## Verdict

The result of review triage, posted as the `Review triage` commit status. See [[triage review]].

## websearch

The `egregore_fulltext::websearch` function (and SQL function in `oneironautics query`) that converts web-search query syntax (`"phrase"`, `or`, `-word`, `word*`) into safe SQLite FTS5 `MATCH` expressions. See [[divining]] and [[Searching the log]].

## Worktree

A git worktree the daemon creates for one issue or pull request, or for an archon that asks for one. See [[Daemon pass]] and [[Archons]].
