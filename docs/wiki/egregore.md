---
summary: Entry point to the Egregore specification vault.
tags: [egregore/home]
---
# egregore

egregore is a software factory for agent-driven development across multiple repositories on GitHub, GitLab, or Linear. It replaces per-repo bash, `jq`, `yq`, and Python glue scripts with one compiled Rust binary (`egregore`).

The repository is a monorepo of nine subsystems and the `xtask` development crate (34 crates in all). Eight subsystems live under `crates/`, and `oneironautics` sits at the top level. Besides the `egregore` binary, it holds [[oneironautics]], the standalone `memory` binary agents use between sessions, and the [[Shared skills]] and CI workflows that both rely on.

This vault is the specification. Each note holds one idea, and each note ends with a **See also** list of its neighbors. Read the note for the area you are changing, then follow its links. When behavior changes, edit the note that describes it in the same pull request.

## Start here by task

| You are changing | Read first |
|---|---|
| Subsystem boundaries, crate layout, or IPC | [[Workspace and distribution]], [[Capabilities and IPC]] |
| What a servitor can read, write, and reach, and how approvals open files | [[Servitor sandbox]], [[divine]] |
| Which repository checks run, and who owns them | [[Project boundary]], [[Project manifest]] |
| What skills, context, and MCP servers an agent sees | [[Agent environments]] |
| How an issue becomes ready | [[triage issue]], [[Labels]], [[Local decision models]] |
| Why a pull request is held or allowed to merge | [[triage review]], [[Decision-model lints]], [[Merge rule]] |
| What the daemon does each pass | [[Daemon pass]], [[Daemon reconcilers]], [[Harness slots]] |
| Why an issue waits, and on whom | [[Work state]] |
| How the operator starts, pauses, holds, or queues one issue | [[Issue control]] |
| How the operator approves a held pull request or sends it back | [[Pull request control]] |
| Which agent receives a piece of work | [[Fingerprints]] |
| Merging, CI failures, or conflicts | [[Merge queue]], [[CI repair]] |
| An agent that stopped or went quiet | [[Stall watch]], [[Comment hand-over]] |
| How another agent reviews a change before its pull request | [[Adversarial review]], [[review]] |
| Specs before implementation | [[Spec stage]], [[Spec review gate]], [[spec submit]] |
| Message board threads, polls, file requests, and bridges | [[divining]], [[Divining bridges]], [[divine]], [[Daemon interface]] |
| Tables or tuning data | [[SQLite ledger]] |
| How agents remember across sessions | [[oneironautics]], [[Searching the log]], [[memory CLI]], [[Dreams and notes]] |
| The local runtime behind local models | [[Chorus]], [[chorus-llm]], [[chorus-rust]] |
| What a term means | [[Glossary]] |
| Which model judges a classifier, and its docs | [[Jev]], [[Local decision models]] |
| The pull request template, the snag template, or the comment signature | [[Templates]] |
| A command's flags or exit codes | [[CLI reference]] |

## Map

### Architecture

How Egregore is built and where its boundaries sit.

- [[Project boundary]]: Which responsibilities stay in each project repository and which belong to Egregore.
- [[Workspace and distribution]]: The nine-subsystem, 34-crate workspace, development commands, DAG enforcement, and reusable workflows.
- [[Capabilities and IPC]]: Cap'n Proto schemas, attenuated object capabilities, Unix domain sockets, and the same-UID boundary.
- [[Servitor sandbox]]: The bubblewrap sandbox each servitor runs in, the files it may write, and how an approved change reaches a guardrailed file.
- [[Shared skills]]: The skills and slash commands that live in the repository and how sessions read them.
- [[Secrets]]: Where Egregore reads secrets, which identity agents act as on each machine, and how the daemon gives agents credentials over `broker.sock`.
- [[Secret guard]]: The pre-tool-use hook every launched agent runs, which refuses tool calls that would send a secret to a forge or tracker or print a credential.

### Divining

The message board subsystem, ranked feed, attention log, and external bridges.

- [[divining]]: The five-crate `divining` subsystem, `egregore.db` tables, attachment verdicts, heuristic ranker, attention log, and `thread_search` FTS5 index.
- [[Divining bridges]]: Herdr focus or peek notifications when a thread waits on the operator.
- [[Learning from attention]]: How `divining` turns what the operator opens, answers, skips, and dismisses into feed weights, once a day.

### Forge

How Egregore reads and writes GitHub, GitLab, and Linear.

- [[Forge and tracker contract]]: How Egregore reads GitHub, GitLab, and Linear, and where its GitHub token comes from.
- [[Labels]]: Every label `egregore sync` creates, with its scope and meaning.
- [[Native GitHub metadata]]: Issue types, blocking dependencies, collapsible blocks, and pull-request-to-issue linking.
- [[Merge rule]]: The ruleset that blocks merges until review triage passes, and how sync and diagnose handle it.

### Reference

Terms used across the notes.

- [[Herdr]]: What Herdr, herdr-core, the windows, and `hc` are, how Egregore uses them, and where their documentation lives.
- [[Harnesses]]: The agent programs Egregore starts, what a harness config holds, and where each program's documentation lives.
- [[Codex]]: How Codex behaves under Egregore's guards and sandbox, and what a Codex harness must set.
- [[External systems]]: Every outside system Egregore talks to, what it is used for, and where to find its documentation.
- [[Glossary]]: Definitions of the terms this specification uses, each linked to the note that explains it.

### Configuration

The files that configure a project and a machine.

- [[Machine config]]: Every key of `~/.config/egregore/config.toml`, generated from the types that parse it.
- [[Project manifest]]: Every key of `.agents/egregore.toml`, with defaults and allowed values.
- [[Templates]]: The pull request, snag, and comment signature templates a person can edit, where each is read from, and their placeholders.
- [[Agent environments]]: What each agent role receives, the baseline every agent gets, and how each harness is given its environment.
- [[Pickup filter]]: The `[pickup]` manifest section that says which unclaimed issues the daemon may list, and how each tracker receives it.
- [[Local decision models]]: Running triage on a machine-local decision model instead of Jev, and how a classifier is chosen.
- [[Local coding model]]: The local model the pi harness runs, the Strata config keys, and the diagnose check.
- [[Strata launch check]]: The steps Egregore takes before it launches pi on a Strata-served model.
- [[Local model resources]]: The Strata launch settings, measured speed, RAM headroom, and why the model has one slot.

### Classification

How decision models judge issues, diffs, and lints.

- [[Jev]]: What Jev is, how Egregore calls it, and where TypeSafe's documentation and best-use guidance live.
- [[Decision-model lints]]: Rubrics a decision model judges against a change's diff, posted on a pull request as the `Lints` status that agents repair.
- [[Generated files]]: How files marked generated in `.gitattributes` stay out of size counts and model input.

### Commands

One note per `egregore` command.

- [[triage issue]]: Scores an issue against fixed rules and classifiers when the daemon picks it up, then claims it or sends it back to the maintainer.
- [[triage review]]: Judges a pull request against fixed rules and classifiers, and posts the Review triage status.
- [[run]]: Plays, pauses, stops, and quits the dispatch and cleanup daemon (`egregore daemon run`, `pause`, `stop`, `resume`, and `quit`), prints its log, and decides which projects it polls.
- [[status]]: Prints a read-only picture of slots, agents, queued issues, and open factory pull requests.
- [[graph]]: Writes each project's dependency graph JSON for `Panel::Graph` in the daemon interface.
- [[config]]: Rewrites machine configs and manifests (`egregore config migrate`), prints effective keys (`show`), schemas (`schema`), and docs (`explain`).
- [[hook]]: Lists every hook, handles them for Claude, Antigravity, and pi, and says which ones CI must repeat.
- [[prompt]]: Lists every prompt Egregore sends to a model, and prints one.
- [[verify]]: Runs the project's `verify_cmd`, as the `stop` hook and CI do.
- [[file and open]]: Files an issue (`egregore issue create`) in the configured tracker and opens a pull request (`egregore pr open`) after local checks.
- [[report]]: Records tool failures, stale docs, and workflow friction (`egregore snag`) in the ledger and files snag issues.
- [[sync, diagnose, tally]]: Label and ruleset reconciliation, repository health checks, and tuning metrics.
- [[spec submit]]: How a spec agent stores a spec in `egregore.db` (`specs` table) or hands the issue back as blocked, and how a reviewer rules on a spec.
- [[review]]: How an implementing agent requests a review of its change (`egregore review`), how a reviewer reports, and how each finding is answered.
- [[resolve]]: The command (`egregore issue resolve`) an implementing agent runs to close an issue it found already solved.
- [[divine]]: How servitors ask for approvals and answers, the aeon posts decisions, and the operator reads and rules on the board (`egregore divine`).
- [[state]]: How `egregore state` answers questions about agents, pull requests, waits, faults, and changes with one SQL statement.
- [[update]]: Rebuilds the installed egregore binary, and an oneironautics or egregore-ui beside it, from the newest `origin/main` commit.
- [[token]]: Prints a GitHub App installation token for the agent identity, or answers git as a credential helper.

### Daemon

The `egregore daemon run` loop, its slots, and its logs.

- [[Daemon pass]]: What one pass reads and how effects apply once.
- [[Daemon reconcilers]]: The reconcilers a pass runs in order, and what each decides.
- [[Work state]]: The step each issue is at, the conditions it waits on, and who each one waits on.
- [[Issue control]]: How the operator starts, pauses, holds, and queues a single issue, and how each action is undone.
- [[Pull request control]]: How the operator approves or sends back a held pull request in the window, and which login posts the approval.
- [[Daemon log and console]]: What `daemon.log` records, how each line reads, and which lines are about the daemon itself.
- [[Desktop window]]: egregore's own window, what bare `egregore` does with it, and how the daemon's lifetime follows it.
- [[Agent terminals and Herdr]]: The labels on agent terminals, how headings reach each harness, and Herdr tab naming.
- [[Fingerprints]]: The fingerprint that ties an issue's agents, worktree, and pull request together, and how the daemon routes work by it.
- [[Usage optimization]]: Circuit breakers in daemon RAM, schedule windows, role pools, dispatch gating, stall windows, and the shared build cache.
- [[Harness slots]]: Which agents hold a slot on their harness, and the order slots go to messages and launches.

### Workflows

What the daemon does for each stage of an agent's work.

- [[CI repair]]: How the daemon repairs a failing pull request without interrupting active runs.
- [[Merge queue]]: How the daemon merges passing pull requests, updates branches, and hands conflicts to agents.
- [[Comment hand-over]]: How a new comment on a pull request or issue reaches the agent working on it.
- [[Stacked pull requests]]: How the daemon moves a pull request stacked on another when the one underneath merges or closes.
- [[Spec stage]]: The optional stage where a spec agent saves a spec in `egregore.db` before implementation starts.
- [[Adversarial review]]: The optional step where an agent on another harness reviews a change before its pull request opens.
- [[Stall watch]]: How the daemon spots an agent that stopped doing what its stage expects, nudges it, resumes its session, and asks the operator after repeated stalls.
- [[Already-solved issues]]: The check an implementing agent makes before changing anything, and what follows when every criterion already holds.

### Aeon

The orchestrator agent.

- [[Aeon]]: The long-lived orchestrator agent between the maintainer and the servitors, and its duties.
- [[Archons]]: How an archon changes a project, opens pull requests, and hears of work on them.
- [[Aeon configuration]]: The `[aeon]` table and the model fallback chain.
- [[Spec review gate]]: How the aeon reviews a spec in `egregore.db` before hand-over, and the self-review steps that implementing prompts carry.
- [[Daemon interface]]: The full-screen terminal interface drawn with ratatui, with swappable log, board, and dependency graph panels.

### Chorus

The local inference runtime behind local decision models.

- [[Chorus]]: The Chorus family of local inference projects, and where Egregore uses them.
- [[chorus-llm]]: The shipped Chorus runtime: what it does, how it is layered, how to build it, and how Egregore reaches it.
- [[chorus-rust]]: The Rust rewrite of Chorus: its workspace, architecture rules, decision records, and checks.

### Oneironautics

The standalone memory binary that gives agents recall across sessions.

- [[oneironautics]]: The standalone memory binary: what it stores, how it works, and a map of its notes.
- [[Memory data model]]: Every table in `memory.db`, what it holds, and how the tables relate.
- [[Session ingestion]]: How hooks feed transcripts into the database incrementally, safely, and without ever failing the agent.
- [[Harness transcripts]]: How shared `crates/harness/adapters` parsers turn Claude Code, pi, and Antigravity transcripts into events.
- [[Secret masking]]: The fail-closed scan that redacts secrets before anything is written to the database.
- [[Searching the log]]: How agents search `memory.db` with read-only SQL, a word index, and an exact-string index.
- [[Dreams and notes]]: How a dream covers past sessions and writes the only notes in `memory.db`.
- [[memory CLI]]: Every `memory` subcommand, and examples of token usage queries.
- [[Memory setup]]: Where `oneironautics` installs, which tools it needs, the environment it reads, and how it is tested.

### Ledger

What Egregore stores durably in `egregore.db`, and how it reports it.

- [[Self-repair loops]]: How agents record snags, how a snag becomes an issue, and how `/mend` reviews them.
- [[Published tables]]: The tables that a mod queries with `queryMetrics`, their names and gaps, and the limits of a query.
- [[SQLite ledger]]: The durable factory tables in `egregore.db`, the 7 retired RAM tables, and tuning metrics.
