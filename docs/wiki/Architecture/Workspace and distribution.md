---
summary: The nine-subsystem, 34-crate workspace, development commands, DAG enforcement, and reusable CI workflows.
tags: [egregore/architecture]
---
# Workspace and distribution

The `egregore` repository is the primary home for shared agentic tooling, skills, and factory workflows. Machine dotfiles hold only host-specific harness wiring, personal profiles, and symlinks into this repository.

## Workspace layout

The Cargo workspace contains 34 crates, and nine subsystems hold 33 of them. Eight subsystems live under `crates/`. `crates/config` belongs to the foundation subsystem and sits beside it, because the desktop window in `ui/` depends on it too. `oneironautics` sits at the top level because it is a product of its own, which machine dotfiles use without the factory:

| Subsystem | Crates | Responsibility |
|---|---|---|
| `crates/foundation/` (8), `crates/config/` (1) | `betterleaks`, `build-commit`, `config`, `contracts`, `contracts-gen`, `fulltext`, `ipc`, `style`, `test-support` | Leaf crates shared across subsystems: secret scanner wrapper, the commit that `--version` prints, composed TOML config and schemas, hand-written IDs and errors, `capnpc`-generated bindings, `websearch()` FTS5 translator, UDS Cap'n Proto transport, Bauhaus UI palette and Kitty helpers, and shared test fixtures. |
| `crates/harness/` (3) | `core`, `adapters`, `env` | Stateless leaf tier for Claude Code, Antigravity, and pi: generic event types, launch builders, hook replies, transcript parsers, environment assembly, guardrails, secret guard, output filter, and usage-limit parsing. |
| `crates/divining/` (5) | `domain`, `rank`, `store`, `server`, `bridge` | Message board, ranked feed, specs, attention log, `thread_search` FTS5 index, Cap'n Proto RPC server, and the Herdr bridge. Owns the `divining` tables in `egregore.db`. See [[divining]]. |
| `oneironautics/` (1) | `oneironautics` | Standalone memory log backed by `~/.local/state/oneironautics/memory.db`, with transcript ingestion, read-only `oneironautics query` (`websearch()`), and notes from dreams. See [[oneironautics]]. |
| `crates/swarm/` (5) | `core`, `store`, `runtime`, `daemon`, `server` | Generic agent, slot pool, archon (long-lived persistent agent) wake policy and pacing engine, durable `swarm` SQLite tables in `egregore.db` (`store`), warm stdio worker pool and hardened `bwrap` profiles, Herdr (`hc`), git, worktrees, Strata, secret broker (`broker.sock`), sleep inhibition, structured `LogStream`, `tokio::signal` shutdown, `WakeRouter`, `aeon` lifecycle supervision, and attenuated `SwarmService` RPC. |
| `crates/factory/` (6) | `classify`, `forge`, `graph`, `ledger`, `rules`, `workflows` | Jev, `chorus-decide`, and CLI harness voting; GitHub, GitLab, Forgejo, and Linear adapters; dependency graph layout and the `factory.sock` server with `GraphViewer`; the durable factory tables in `egregore.db`; triage rules, lints, and pickup filters; issue, spec, PR, CI repair, and merge queue workflows. |
| `crates/interface/` (1) | `egregore-interface` | Ratatui terminal interface consuming `crates/foundation/style` and Cap'n Proto capabilities (`FeedViewer`, `LogStream`, `SwarmObserver`, `DaemonControl`, `GraphViewer`). See [[Daemon interface]]. |
| `crates/client/` (1) | `egregore-client` | The client side of `divining.sock`, `swarm.sock`, and `factory.sock`, which links no store and no SQLite, for the CLI, the terminal interface, and `ui/`. See [[Capabilities and IPC#The client]]. |
| `crates/egregore/`, `crates/integration/` (2) | `egregore`, `integration` | Thin CLI binary wiring subsystems, RPC host (`DaemonRpcHost`), and hooks, plus walking-skeleton integration tests. |

Two crates sit outside the subsystems. `xtask/` holds the development commands. `fuzz/` holds the fuzz targets and is not a workspace member, because `cargo fuzz` needs nightly and the workspace's checks run on the pinned stable toolchain.

## Development commands

`cargo xtask` is the one place for commands that work on this repository. The `egregore` binary holds only the commands that people running the factory use. `.cargo/config.toml` defines the alias, and `cargo xtask help` lists every command.

`cargo xtask check` runs `fmt`, `clippy`, `doc`, `crate-boundaries`, `test`, and `scorer`. It continues past a failed check and ends with the names of the checks that failed. `test` runs under `cargo nextest`, which runs tests from different programs at the same time, and `cargo xtask setup` names the install command when it is missing. The project's `verify_cmd` is `["cargo", "xtask", "check"]`, so the `stop` hook and CI run the same list. `cargo xtask <name>` runs one check alone. `cargo xtask` without a command prints the help and exits with failure.

The commands for the window in `ui/` are under `cargo xtask ui`, which lists them when it runs without a subcommand:

| Command | What it does |
|---|---|
| `cargo xtask ui check` | Checks the format of the window's code, then runs its tests |
| `cargo xtask ui mods` | Runs the Bun tests of the bundled mods, and checks that the command reference is current |
| `cargo xtask ui docs` | Regenerates `ui/docs/commands.md` |
| `cargo xtask ui api` | Regenerates the mod API declarations in `ui/api/`. `--bless` also records them as released, and fails on a change that breaks mods without a new [[Desktop window#Mod API version\|mod API version]]. It needs Bun |
| `cargo xtask ui notices` | Regenerates `ui/THIRD-PARTY-NOTICES` |

`check` leaves the window out, because its first build takes minutes and the `stop` hook runs `check` in every session. The `Window` job of the `CI` workflow runs `ui check` and `ui mods` on Linux and macOS, and a failure blocks the merge. It skips the tests when nothing it watches has changed: `ui/`, `xtask`, `rust-toolchain.toml`, the workflow file, and the crates the window compiles (`crates/client`, `crates/config`, `crates/divining/domain`, `crates/divining/rank`, `crates/foundation`, `crates/harness/core`, and `crates/swarm/core`).

## Fuzz targets

Each file in `fuzz/fuzz_targets/` is a `cargo fuzz` target for functions that parse text Egregore does not control, such as issue bodies, diffs, shell commands, and config files. A target fails on a panic, on an input that takes longer than ten seconds, and on a broken invariant, such as an `attribution_lines` result that is not part of its input.

```sh
cargo xtask fuzz shell_command --seconds 300
```

`cargo xtask setup` names the install commands for `cargo-fuzz` and nightly when they are missing. `.github/workflows/fuzz.yml` fuzzes every target for an hour each week, when the weekly mutation run starts, and uploads an input that fails.

A run saves an input that fails under `fuzz/artifacts/<target>/`. When you fix what it found, add the input to `fuzz/corpus/<target>/` under a name with an extension. Git ignores the inputs without one, which are those that runs add. A seed never holds a real secret, token, or private path.

## Dependency DAG and enforcement

The workspace enforces a strict subsystem dependency DAG in `xtask/src/crate_boundaries.rs`, run by `cargo xtask crate-boundaries`, `.githooks/pre-commit`, and the `CI` workflow. It reads the packages of the root workspace and of `ui/`:

- `crates/foundation/*` and `crates/config` depend only on each other. Every rule below that allows `crates/foundation/*` allows `crates/config`. `crates/foundation/style` is restricted to `crates/interface/`, `crates/egregore/`, and `crates/integration/`.
- `crates/harness/*` depends only on `crates/foundation/*`.
- `oneironautics/` and `crates/swarm/` depend only on `crates/foundation/*` and `crates/harness/*`.
- `crates/divining/`, `crates/factory/`, and `crates/interface/` depend only on `crates/foundation/*` (never `crates/harness/*`).
- `crates/client/` depends on `crates/foundation/*`, `crates/divining/`, and `crates/swarm/`.
- `ui/` depends on `crates/foundation/*` and `crates/client/`.
- `crates/divining/`, `crates/swarm/`, and `crates/factory/` may depend on `crates/client/` for tests only, to call their own sockets.
- No package of `crates/client/` or `ui/` may reach `rusqlite`. The check follows every dependency of the package, then the normal and build dependencies of each workspace package they lead to, and names the path. This rule is what keeps the store and server crates of `divining` and `swarm` out of the client.
- No stateful subsystem imports another stateful subsystem's implementation crate. Cross-subsystem calls go through Cap'n Proto object capabilities; see [[Capabilities and IPC]].
- Among `crates/swarm/*`, only `egregore-swarm-store` may depend on `rusqlite`.
- `xtask` depends on no workspace package, and no workspace package depends on `xtask`. `cargo xtask setup` therefore compiles on a machine that lacks `capnp`.
- Every crate belongs to a subsystem or is `xtask`. The check rejects a crate in any other directory, such as `crates/stray` or a top-level `foundation/ipc`.
- `crates/foundation/contracts-gen` omits `[lints] workspace = true` so `capnpc`-generated `#[allow(...)]` output does not weaken root lints, and is excluded from `cargo mutants`.
- Every other library crate root, `crates/egregore/src/main.rs`, and `xtask/src/main.rs` opens with `#![cfg_attr(not(test), deny(unused_crate_dependencies))]`.

Verify the workspace layout locally with:

```sh
cargo xtask crate-boundaries
```

## Public repository and workflows

`xarillian/egregore` is public so target repositories can call the centralized reusable review-triage workflow through `workflow_call`:

- GitHub repositories whose [[triage review#Where it runs|review triage runs in CI]] carry `.github/workflows/egregore.yml`, written by `egregore sync` (pinned to `--egregore-ref`, `main` by default), calling `.github/workflows/review-triage.yml`.
- Forgejo projects call `.forgejo/workflows/review-triage.yml`, kept identical to the GitHub workflow by a test.
- `.github/workflows/egregore-binary.yml` builds Egregore on each push to `main` and saves the binary in the Actions cache under its commit. Review triage in this repository runs that binary, and compiles Egregore when the cache has none for the commit. Other repositories cannot read this cache, so their review triage always compiles.
- On GitLab, `egregore sync` reconciles labels only.
- The integration tests of `crates/egregore` and of `crates/integration` each build as one program, `tests/suite/main.rs`, with a module for each test file. An edit to a low-level crate therefore links two test programs instead of 75. Run one file's tests with a name filter, such as `cargo test --package egregore-integration --test suite strata::`.
- Mutation testing enforces per-package floors declared in `.cargo/mutants-policy.toml` (Tier 1 at 95%, Tier 2 at 90%, and Tier 3 at 80%) with crate-local tests (`test_workspace = false`). Pull requests run `cargo xtask mutants`, which mutates only the diff, through `.github/workflows/mutants-pr.yml`. The `CI` workflow calls it, so a failing score blocks the merge. They fail when 10 or more viable mutants fall below their floor. The same command checks a branch locally against `origin/main`. `ui/` is a second Cargo workspace, so its mutants run in jobs of their own (`--workspace ui`), under the settings in `ui/.cargo/mutants.toml`. A `Plan` job counts the mutants of the diff with `cargo xtask mutants-plan`. `[pr_mutants_per_shard]` in the policy file sets how many mutants one shard runs, so a larger diff starts more jobs and a workspace without mutants starts none. The `Score` job scores the shards of a workspace together with `cargo xtask mutants-score --floors pr`. If a shard fails, the `Score` job is skipped and the workflow fails. On a runner, cargo-mutants builds in the checkout (`--in-place`), so it reuses the dependencies in the cached `target/`. The mutants of `ui/` run in the checkout on a workstation too, because cargo-mutants rewrites outward `path`s in a copy only under `[dependencies]`, `[replace]`, and `[patch]`, and the window declares some under `[target]`. A local run therefore changes files in `ui/` while it lasts. The `Test` and `Window` jobs save those caches. Pull requests only restore them, because the caches of every pull request together exceed the 10 GB that GitHub keeps. The `Caches` workflow saves them for an `epic/**` branch when a push changes its manifests, and the pull request of an epic saves its own. To save them for another base branch, dispatch the `CI` workflow on that branch. Weekly runs group the workspace into nine jobs (`Foundation`, `Harness`, `Divining`, `Oneironautics`, `Swarm`, `Factory`, `Interface`, `Xtask`, and `Egregore`) through `.github/workflows/mutants.yml`. The `[subsystems]` table in the policy file maps each job to its directories, and `Egregore` covers `crates/client`, `crates/egregore`, and `crates/integration`. Each job runs `cargo xtask mutants-subsystem`, and the `Score` job scores every tracked package with `cargo xtask mutants-score`. The `ui` subsystem is too large for one job, so it runs in shards, and it counts as missing unless every shard reports. A package of `ui/` that scores below its floor has its best weekly score in the `[recorded]` table. A lower score fails the weekly run, and a better one replaces the recorded one.
- Outside GitHub Actions, mutation runs share the systemd user slice `egregore-mutants.slice`, which may use a quarter of the machine's memory, no swap, and half of its CPUs. A second run waits until the first one ends. When the slice reaches its memory limit, the kernel kills the largest process in it, so a mutant that allocates without end fails its tests and counts as caught. The copies that cargo-mutants builds go to `/var/tmp`, because `/tmp` is often held in memory. Without a systemd user session, as in the [[Servitor sandbox]] or on macOS, the command fails before any mutant runs. The daemon's agents run in a slice of their own, `egregore-agents.slice` (see [[Usage optimization#CPU and memory limits]]).
- `.cargo/config.toml` aliases `cargo mutants` to a command that prints the capped commands and fails. The alias applies in the checkout and in every worktree below it.

## See also

- [[Capabilities and IPC]]
- [[Glossary]]
- [[Project boundary]]
- [[Shared skills]]
- [[sync, diagnose, tally]]
