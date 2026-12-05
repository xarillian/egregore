# Architecture and specification

Read [the specification](docs/SPEC.md) before designing or implementing factory features.

# Engineering rules

- Do not add `unwrap`, `expect`, `panic!`, `todo!`, `unimplemented!`, `unreachable!`, or `std::process::exit` in non-test code. Return `Result` or `ExitCode` instead.
- Prefer `From`, `Into`, `TryFrom`, and `TryInto` over numeric `as` casts.
- Do not silence errors with `.unwrap_or_default()` or `let _ = ...` unless discarding the result is explicitly part of the contract.
- Do not add `#[allow(...)]` attributes or weaken workspace lints in `Cargo.toml` or `clippy.toml`.
- Keep functions small, single-purpose, and free of duplicated logic.
- Default to private fields and narrow visibility (`pub(crate)` when internal sharing suffices).
- Do not edit files listed in `.agents/guardrails` without maintainer authorization.
- Every library crate root (`src/lib.rs`) must open with `#![cfg_attr(not(test), deny(unused_crate_dependencies))]`.

# Documentation and comments

- Apply the `humanize` and `humanize-technical` standards to all markdown prose, documentation comments, and inline comments.
- Use comments only for non-obvious contracts, invariants, or rationale. Do not paraphrase what the code already states.
- Use third-person declarative verbs in `///` doc comments (`Returns...`, `Checks...`) and imperative verbs in `//` implementation comments.

# Verification

Run all checks after edits and before committing:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
cargo test --all-targets
cargo run -- doctor
```

Weekly mutation testing (`cargo mutants` with `cargo nextest`) runs via `.github/workflows/mutants.yml` targeting at least 95% caught mutants. Every PR should keep unit and walking-skeleton integration tests strong enough to catch mutations in new code.
