# Architecture and specification

Read [the specification](docs/wiki/egregore.md), an Obsidian vault with one note per topic, before designing or implementing factory features.

A design spec for one change lives in `.agents/specs/`, named `<YYYY-MM-DD>-<slug>.md`. Specs are working documents, and the vault remains the record of how the factory works.

## Crate boundaries

The workspace follows the pillar DAG enforced by `egregore diagnose --pillar-dag`, `.githooks/pre-commit`, and CI:

- `crates/foundation/` holds shared leaf crates: `betterleaks`, `style` (UI crates only), `contracts-gen` (pure `capnpc` output), `contracts` (IDs, `Error`, XDG paths, cross-pillar contracts), `config` (composed TOML config, migrations, and JSON schemas), `ipc` (UDS Cap'n Proto transport), `fulltext` (`websearch()`), and `test-support`.
- `crates/harness/` (`core`, `adapters`, `env`) is a stateless leaf library tier depending only on `crates/foundation/` (never `style`).
- `crates/divining/` (`domain`, `rank`, `store`, `server`, `bridge`) owns the message board, specs, and ranked feed in `egregore.db`. Depends only on `crates/foundation/`.
- `oneironautics/` owns standalone `memory.db` and transcript/memory tooling. Depends only on `crates/foundation/` and `crates/harness/`.
- `crates/swarm/` (`core`, `runtime`, `daemon`, `server`) owns generic agent/slot/Herdr/Strata/secrets orchestration and `tokio::signal` shutdown, with zero SQLite tables (live state in RAM served over Cap'n Proto RPC). Depends only on `crates/foundation/` and `crates/harness/`.
- `crates/factory/` (`rules`, `graph`, `forge`, `classify`, `ledger`, `workflows`) owns trackers, forges, classifiers, dependency graphs, durable factory tables in `egregore.db`, and PR/issue workflows. Depends only on `crates/foundation/`.
- `crates/interface/` draws the daemon's full-screen ratatui TUI (`l` log, `m` board, `g` graph). Depends only on `crates/foundation/` (including `crates/foundation/style`) and talks to `divining`, `swarm`, and `factory` strictly over Cap'n Proto RPC.
- `crates/egregore/` is the thin CLI binary wiring pillars, RPC host, and daemon, and `crates/integration/` holds walking-skeleton integration tests.

No stateful pillar may import another stateful pillar's implementation crate. Cross-pillar calls go through Cap'n Proto object capabilities.

# Engineering rules

- Do not add `unwrap`, `expect`, `panic!`, `todo`, `unimplemented`, `unreachable`, or `std::process::exit` in non-test code. Return `Result` or `ExitCode` instead.
- Do not take `bool` parameters in functions (`max-fn-params-bools = 0`, `fn_params_excessive_bools = "deny"`) or hold more than one `bool` field in a struct (`max-struct-bools = 1`, `struct_excessive_bools = "deny"`). Use a two-variant enum instead.
- Prefer `From`, `Into`, `TryFrom`, and `TryInto` over numeric `as` casts.
- Do not silence errors with `.unwrap_or_default()` or `let _ = ...` unless discarding the result is explicitly part of the contract.
- Do not add `#[allow(...)]` attributes or weaken workspace lints in `Cargo.toml` or `clippy.toml`.
- Keep functions small, single-purpose, and free of duplicated logic.
- Default to private fields and narrow visibility (`pub(crate)` when internal sharing suffices).
- Do not edit files listed in `.agents/guardrails` without maintainer authorization. Ask for it with `egregore divine approval --file <path> <new file> <reason>`, one `--file` per file.
- Every library crate root (`src/lib.rs`, except `crates/foundation/contracts-gen/src/lib.rs`) and `crates/egregore/src/main.rs` must open with `#![cfg_attr(not(test), deny(unused_crate_dependencies))]`.
- Unit tests must be in "Setup", "Execute", "Assert" format. Tests that are not in that format that you encounter should be updated.

# Documentation and comments

- Apply the `humanize` and `humanize-technical` standards to all markdown prose, documentation comments, and inline comments.
- Use comments only for non-obvious contracts, invariants, or rationale. Do not paraphrase what the code already states.
- Use third-person declarative verbs in `///` doc comments (`Returns...`, `Checks...`) and imperative verbs in `//` implementation comments.

# Writing issues

An agent that writes an issue gives an accurate account of what is known and what is not, and leaves every decision to the maintainer.

- State only what the maintainer said, what the code shows, and what was measured. Say which one each statement is.
- Put every choice that cannot be traced to the maintainer's own words under "Open". Give the author's recommendation and what would change it.
- Record a choice as decided only when the maintainer made it, and say where they said so.
- Triage comes after the issue exists and belongs to the maintainer. Do not write an issue to pass it, to avoid a hold, or to satisfy a classifier.
- Do not consult `.agents/classifiers/` or earlier triage feedback to write an issue.
- Do not revise an issue from triage feedback unless the maintainer asks.

The `issue-authoring` skill covers how to file. Draft in `.github/ISSUE_TEMPLATE/implementation-issue-template.md`.

# Verification

Run all checks after edits and before committing:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo test --workspace --all-targets
cargo run --package egregore -- diagnose
cargo run --package egregore -- diagnose --pillar-dag
```

Mutation testing runs against per-package floors in `.cargo/mutants-policy.toml` (90% or 95% for raw-logic crates, 80% for baseline crates) using crate-local tests (`test_workspace = false` in `.cargo/mutants.toml`). Pull requests run diff-scoped `cargo mutants --in-diff` in one job (`Mutation testing / Diff`) through `.github/workflows/mutants-pr.yml` and fail when 10 or more viable mutants score below their floor. Weekly scheduled runs test all eight pillars in parallel (`Foundation`, `Harness`, `Divining`, `Oneironautics`, `Swarm`, `Factory`, `Interface`, and `Apps`) through `.github/workflows/mutants.yml`. Keep unit and walking-skeleton integration tests strong enough to catch mutations in new code.
