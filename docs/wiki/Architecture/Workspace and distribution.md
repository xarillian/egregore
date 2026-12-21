---
summary: The eight-pillar, 28-crate workspace, DAG enforcement, and reusable CI workflows.
tags: [egregore/architecture]
---
# Workspace and distribution

The `egregore` repository is the primary home for shared agentic tooling, skills, and factory workflows. Machine dotfiles (`~/.agents`) hold only host-specific harness wiring, personal profiles, and symlinks into this repository.

## Workspace layout

The Cargo workspace contains 28 crates organized into eight top-level pillar directories:

| Pillar | Crates | Responsibility |
|---|---|---|
| `foundation/` (8) | `betterleaks`, `config`, `contracts`, `contracts-gen`, `fulltext`, `ipc`, `style`, `test-support` | Leaf crates shared across pillars: secret scanner wrapper, composed TOML config and schemas, hand-written IDs and errors, `capnpc`-generated bindings, `websearch()` FTS5 translator, UDS Cap'n Proto transport, Bauhaus UI palette and Kitty helpers, and shared test fixtures. |
| `harness/` (3) | `core`, `adapters`, `env` | Stateless leaf tier for Claude Code, Antigravity, and pi: generic event types, launch builders, hook replies, transcript parsers, environment assembly, guardrails, secret guard, output filter, and usage-limit parsing. |
| `divining/` (5) | `domain`, `rank`, `store`, `server`, `bridge` | Message board, ranked feed, specs, attention log, `thread_search` FTS5 index, Cap'n Proto RPC server, and Discord and Herdr bridges. Owns the `divining` tables in `egregore.db`. See [[divining]]. |
| `oneironautics/` (1) | `oneironautics` | Standalone `memory` binary backed by `~/.agents/insights/memory.db`, with transcript ingestion, `memory query` (`websearch()`), non-binding dated notes, dreaming and salience pipeline, and `OneironauticsService` RPC. See [[oneironautics]]. |
| `swarm/` (4) | `core`, `runtime`, `daemon`, `server` | Generic agent, slot pool, mailbox, terminal activity stall tracking, Herdr (`hc`), git, worktrees, Strata, secret broker (`broker.sock`), sleep inhibition, structured `LogStream`, `tokio::signal` shutdown, and `SwarmService` RPC. Owns zero SQLite tables; live state lives in RAM. |
| `factory/` (6) | `classify`, `forge`, `graph`, `ledger`, `rules`, `workflows` | Jev, `chorus-decide`, and CLI harness voting; GitHub, GitLab, Forgejo, and Linear adapters; dependency graph layout and `GraphViewer` RPC; 14 durable factory tables in `egregore.db`; triage rules, lints, and pickup filters; issue, spec, PR, CI repair, merge queue, and pillar DAG workflows. |
| `interface/` (1) | `egregore-interface` | Ratatui terminal interface consuming `foundation/style` and Cap'n Proto capabilities (`FeedViewer`, `LogStream`, `SwarmObserver`, `DaemonControl`, `GraphViewer`). See [[Daemon interface]]. |
| `apps/` (2) | `egregore`, `integration` | Thin CLI binary wiring pillars, RPC host (`DaemonRpcHost`), and hooks, plus walking-skeleton integration tests. |

## Dependency DAG and enforcement

The workspace enforces a strict pillar dependency DAG in `factory/workflows/src/pillar_dag.rs`, run by `egregore diagnose --pillar-dag`, `.githooks/pre-commit`, and CI:

- `foundation/*` depends only on `foundation/*`. `foundation/style` is restricted to `interface/` and `apps/`.
- `harness/*` depends only on `foundation/*`.
- `oneironautics/` and `swarm/` depend only on `foundation/*` and `harness/*`.
- `divining/`, `factory/`, and `interface/` depend only on `foundation/*` (never `harness/*`).
- No stateful pillar imports another stateful pillar's implementation crate. Cross-pillar calls go through Cap'n Proto object capabilities; see [[Capabilities and IPC]].
- `swarm/*` must not depend on `rusqlite` (zero SQLite tables).
- Legacy `crates/*` packages are rejected.
- `foundation/contracts-gen` omits `[lints] workspace = true` so `capnpc`-generated `#[allow(...)]` output does not weaken root lints, and is excluded from `cargo mutants`.
- Every other library crate root and `apps/egregore/src/main.rs` opens with `#![cfg_attr(not(test), deny(unused_crate_dependencies))]`.

Verify the workspace layout locally with:

```sh
cargo run --package egregore -- diagnose --pillar-dag
```

## Public repository and workflows

`xarillian/egregore` is public so target repositories can call the centralized reusable review-triage workflow through `workflow_call`:

- GitHub repositories carry `.github/workflows/egregore.yml`, written by `egregore sync` (pinned to `--egregore-ref`, `main` by default), calling `.github/workflows/review-triage.yml`.
- Forgejo projects call `.forgejo/workflows/review-triage.yml`, kept identical to the GitHub workflow by a test.
- On GitLab, `egregore sync` reconciles labels only.
- Mutation testing enforces per-package floors declared in `.cargo/mutants-policy.toml` (90% or 95% for raw-logic crates, 80% for baseline crates) with crate-local tests (`test_workspace = false`). Pull requests run diff-scoped `cargo mutants --in-diff` in a single `Mutation testing / Diff` job through `.github/workflows/mutants-pr.yml` and fail when 10 or more viable mutants fall below their floor. Weekly runs group the workspace into eight pillar jobs (`Foundation`, `Harness`, `Divining`, `Oneironautics`, `Swarm`, `Factory`, `Interface`, and `Apps`) through `.github/workflows/mutants.yml` and score every tracked package in the `Score` job.

## See also

- [[Capabilities and IPC]]
- [[Glossary]]
- [[Project boundary]]
- [[Shared skills]]
- [[sync, diagnose, brief, tally]]
