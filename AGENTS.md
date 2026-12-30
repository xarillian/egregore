# Architecture
- The [egregore Wiki](docs/wiki/egregore.md) is an Obsidian vault that covers egregore's functionality and structure. Before designing or implementing egregore features, read it.
    - If you find pieces of the Wiki that disagree with the code, update them or raise them.
- A [README](README.md) is a guide for humans. Keep it technical and skimmable. Over ~120 lines and we are too far gone. Every line should be impactful and earn its keep. A README is not an implementation log.
    - Tables and other figures do not count toward the line count.
    - Make use of the `humanize` and `humanize-technical` skills when writing a README.

# Collaboration
- Issues are tracked in GitHub

# Engineering
- Do not add `unwrap`, `expect`, `panic!`, `todo`, `unimplemented`, `unreachable`, or `std::process::exit` in non-test code. Return `Result` or `ExitCode` instead.
- Do not take `bool` parameters in functions (`max-fn-params-bools = 0`, `fn_params_excessive_bools = "deny"`) or hold more than one `bool` field in a struct (`max-struct-bools = 1`, `struct_excessive_bools = "deny"`). Use a two-variant enum instead.
- Do not add `#[allow(...)]` attributes or weaken workspace lints in `Cargo.toml` or `clippy.toml`.
- Keep functions small, single-purpose, and free of duplicated logic.
- Default to private fields and narrow visibility (`pub(crate)` when internal sharing suffices).
- Do not edit files listed in `.agents/guardrails` without maintainer authorization. Ask for it with `egregore divine approval --file <path> <new file> <reason>`, one `--file` per file.

## Documentation
- Apply the `humanize` and `humanize-technical` standards to all markdown prose, documentation comments, and inline comments.
- Apply the "Comment Style" section to markdown prose.
- Do not personify CI or other tooling, in prose, comments, or program output. Name the workflow, job, or command, and state what it includes or where a check runs. For example, write "The mutation tests run in the `Mutation testing` workflow", not "CI runs them".

## Ownership & Errors
- Do not silence errors with `.unwrap_or_default()` or `let _ = ...`. Handle the error or return it.

## Naming & Vocabulary
- It is vital that code reads storybook.
    - A name states what the code does or produces (or both!) in words the code already uses.
- We should prefer names that say what is happening; the repo is good at this, train on its vocab.
- Use the style that is around you. Don't make up names or concepts. Don't bulldoze over existing concepts.
- Use the technical term the code already uses for a quantity, such as `max_diff_lines`. Never coin a casual one, such as `diff_room` or "too long".

## Rust & Lints
- Workspace lints are opt-in per crate. Every crate's Cargo.toml has `[lints]` with `workspace = true`, except `crates/foundation/contracts-gen`, whose generated code carries `#[allow(...)]`.
- Every crate root (`lib.rs`, `main.rs`) opens with `#![cfg_attr(not(test), deny(unused_crate_dependencies))]`, except `oneironautics/src/main.rs`.
- Do not fight the linter or work around it. It is there for a reason.
- `ui/` is a separate Cargo workspace, and the workspace lints do not cover it. Follow these rules in the code you write there anyway. `ui/AGENTS.md` holds its own.
- Use `From`/`Into` and `TryFrom`/`TryInto`, not numeric `as` casts. `as` silently truncates or wraps across 32-bit/64-bit targets.

## Comments
### When to Comment
- Comments are rare. Write them only after writing code.
- A comment must do one of four things: a) define "why" code was written, meaning the decision space or business case, b) state the contract that isn't obvious from the signature, such as units, edge cases, and guarantees, c) explain something tricky or odd, d) leave a note for future development. In case c), we can likely simplify.
- Comments must not paraphrase the code, unless the restatement completes an explanation that the comments around it give.
- If a name requires a comment, the name is wrong. Rename until the comment adds nothing, then remove the comment.
- When commenting, make use of the `/humanize-technical` skill.

### Comment Style
- Use precise technical vocabulary instead of circumlocutions.
- Avoid metonymy. Make the function, type, or caller the subject instead of the immediate value. Adopt the world of Forms. For example, write "Re-queue the transcript if the delta is full", not "A small delta lists the request again". 
- Lean towards scannable comments rather than aphoristic ones.
- Remember: In API docs, a caller scanning hover-text in their IDE wants primary behavior -> timing/delivery guarantee -> edge case, in that order.
- Rust uses third-person declarative verbs for `///` doc comments (such as `Returns...`, `Drops...`, and `Caps...`).
- Rust uses imperative verbs for `//` implementation comments (such as `Bound...`, `Re-queue...`, and `Drop...`).

## Testing
- Do not write unit tests for trivial behavior, compiler-enforced invariants, or private implementation details.
- If a unit test would break during a behavior-preserving refactor, it is testing the wrong thing.
- Test names should be descriptive, even if this adds verbosity. A test name should describe exactly what is being tested.
- Tests should stand on their own. Share a fixture only when several test files or crates need it: in `tests/suite/support` within one crate, or in `crates/foundation/test-support` across crates.
- An integration test file in `crates/egregore` or `crates/integration` goes in `tests/suite/`, with a `mod` line in `main.rs`. The compiler ignores a file without one.
- When a rule must hold for every input to a function, add a property test with `proptest`. For example, a parser must accept everything its writer produces, and a ranking must not depend on input order.
- When the input of a property test combines several states, generate them independently, so that every combination occurs. Exclude a combination only when the types or the code under test make it impossible, and name that code in a comment. For example, an issue can have an open pull request while its spec waits for review.
- Unit tests take the "Setup / Execute / Assert" form. Update any test you encounter that does not.
- If a test is flaky and it is not related to your work, it is still your responsibility to fix it as the one who noticed.

# Verification
Run all checks after edits and before committing:

```sh
egregore verify                           # `cargo xtask check`: every check, past failures
cargo run --package egregore -- diagnose  # machine and factory configuration, which `check` leaves out
cargo xtask ui check                      # the window's format and tests, after a change to `ui/` or `crates/config`
```

`check` does not include the mutation tests. The `Mutation testing` job of the `CI` workflow includes them on every pull request, and a score below the floor blocks the merge.

- Never run mutation tests on this machine, whether with `cargo xtask mutants`, `cargo xtask mutants-subsystem`, or `cargo mutants`. They take the CPU and memory that the other agents need. Open the pull request without a local run, even when a spec asks for one.
- Read the score from the `Mutation testing` job. If it is below the floor, add tests for the missed mutants that the job lists, and push.
- `egregore verify` records the pass, so the `stop` hook does not repeat the checks when you finish. `cargo xtask check` runs the same checks and records nothing.
- Rerun one failed check by name, such as `cargo xtask clippy`. `cargo xtask help` will list them.
- `cargo xtask` runs cargo with `--locked`. After you change a dependency, run `cargo check` first to update `Cargo.lock`.
