# Egregore

Egregore is a GitHub-native software factory and shared agentic monorepo. Each project repository owns its domain tests, linters, guardrails, and classifiers while Egregore manages triage, worktrees, agent scheduling, shared skills, CI self-repair, and telemetry.

See [the full specification](docs/SPEC.md) for the workspace architecture, pluggable tracker and classifier ports, `.agents/egregore.toml` schema, SQLite ledger, and phased roadmap.

## Workspace layout

- `crates/domain`: Pure domain types, config validation, guardrail matching, fixed triage rules, classifier scoring, Markdown summary rendering, and port traits.
- `crates/engine`: Orchestration workflows (`triage`, `sync`, `doctor`) depending only on `egregore-domain`.
- `crates/adapters`: Concrete adapters for GitHub (`CodeForge` and `IssueTracker`), Linear (`IssueTracker`), Jev (`ClassifierBackend`), CLI harness voting (`ClassifierBackend`), local decision models through `chorus-decide` (`ClassifierBackend`), local git/rule commands, and SQLite ledger storage.
- `crates/cli`: The `egregore` CLI binary.
- `crates/integration`: Workspace walking-skeleton tests against local HTTP servers, throwaway git repositories, and SQLite.

## Build and test

Requires the pinned Rust toolchain in `rust-toolchain.toml`.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo test --workspace --all-targets
cargo run --package egregore -- diagnose
```
