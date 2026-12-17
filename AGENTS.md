# Architecture and specification

Read [the specification](docs/egregore-spec/egregore.md), an Obsidian vault with one note per topic, before designing or implementing factory features.

A design spec for one change lives in `.agents/specs/`, named `<YYYY-MM-DD>-<slug>.md`. Specs are working documents, and the vault remains the record of how the factory works.

## Crate boundaries

- `crates/domain` holds pure domain logic and port traits (`IssueTracker`, `CodeForge`, `ClassifierBackend`, `GitInspector`, `RuleRunner`, `LedgerStore`, `PaneManager`). Never add HTTP, SQLite, or CLI dependencies to `crates/domain`.
- `crates/engine` holds application orchestration depending only on `egregore-domain`. Never import concrete adapters into `crates/engine`.
- `crates/forge` implements `IssueTracker` and `CodeForge` for GitHub, GitLab, Forgejo, and Linear.
- `crates/ledger` implements `LedgerStore` on SQLite, including daemon polling state, runs, triage, issue stages, decisions, and snags.
- `crates/classify` implements `ClassifierBackend` and `DecisionModel` for Jev, `chorus-decide`, and CLI harness voting.
- `crates/harnesses` manages agent environment preparation, agent identity and the servitor's `gh` and `glab` wrappers, hook templates, usage-limit parsing, and launch command construction for Claude Code, Antigravity, and Pi.
- `crates/runtime` implements local system adapters: Herdr (`hc`) terminal launching and window commands, Strata server integration, git and worktree management, daemon logging, notifications, sleep inhibition, secret scanning, the secrets file and password-manager reads, and the daemon's credential socket.
- `crates/interface` draws the daemon's full-screen interface with ratatui. It depends on `egregore-domain` only, and reaches the ledger and Herdr through the `Operator` the CLI gives it.
- `crates/cli` parses arguments and wires concrete adapters.
- `crates/integration` houses walking-skeleton integration tests.
- `crates/test-support` writes the fixtures more than one crate's tests need, such as a script another test thread's fork must not hold open for writing.

# Engineering rules

- Do not add `unwrap`, `expect`, `panic!`, `todo`, `unimplemented`, `unreachable`, or `std::process::exit` in non-test code. Return `Result` or `ExitCode` instead.
- Do not take `bool` parameters in functions (`max-fn-params-bools = 0`, `fn_params_excessive_bools = "deny"`) or hold more than one `bool` field in a struct (`max-struct-bools = 1`, `struct_excessive_bools = "deny"`). Use a two-variant enum instead.
- Prefer `From`, `Into`, `TryFrom`, and `TryInto` over numeric `as` casts.
- Do not silence errors with `.unwrap_or_default()` or `let _ = ...` unless discarding the result is explicitly part of the contract.
- Do not add `#[allow(...)]` attributes or weaken workspace lints in `Cargo.toml` or `clippy.toml`.
- Keep functions small, single-purpose, and free of duplicated logic.
- Default to private fields and narrow visibility (`pub(crate)` when internal sharing suffices).
- Do not edit files listed in `.agents/guardrails` without maintainer authorization. Ask for it with `egregore decision ask <issue> --file <path> <reason>`, one `--file` per file.
- Every library crate root (`crates/*/src/lib.rs`) and `crates/cli/src/main.rs` must open with `#![cfg_attr(not(test), deny(unused_crate_dependencies))]`.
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
```

Weekly mutation testing (`cargo mutants` with `cargo nextest`) runs via `.github/workflows/mutants.yml` targeting at least 95% caught mutants. Keep unit and walking-skeleton integration tests strong enough to catch mutations in new code.
