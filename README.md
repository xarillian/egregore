# Egregore

Egregore is a GitHub-native software factory for agent-driven development across multiple repositories. It separates delivery orchestration from project domain assurances so each repository owns its tests, linters, guardrails, and classifiers while Egregore manages triage, worktrees, agent scheduling, CI self-repair, and telemetry.

See [the full specification](docs/SPEC.md) for the architecture, GitHub label contract, per-project `.agents/egregore.toml` schema, SQLite ledger, and phased roadmap.

## Status

Initial repository scaffold and specification. Currently implemented:

- Canonical `egregore:*` and priority (`p0` to `p3`) label definitions (`egregore labels`).
- Guardrail and protected-file pattern matcher (`egregore::guardrails`).
- GitHub issue readiness fixed-rule checker (`egregore::issue_rules`).

## Build and test

Requires the pinned Rust toolchain in `rust-toolchain.toml`.

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- labels
```
