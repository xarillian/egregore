---
summary: "The Rust rewrite of Chorus: its workspace, architecture rules, decision records, and checks."
tags: [egregore/chorus]
---
# chorus-rust

`chorus-rust` is a private repository at `xarillian/chorus-rust`, the rewrite of [[chorus-llm]] in Rust (ADR-001). It is a rewrite and not a port: the C++ code serves as reference. Once it is ready it merges into `chorus-llm` with `git merge --allow-unrelated-histories` and ships under the name Chorus-llm. The C ABI stays, but it may change. `llama.cpp` is reached through a small C shim, and Godot through godot-rust.

The maintainer owns the architecture, and agents build inside it.

## Workspace

| Member | Holds |
|---|---|
| `crates/contract` | The domain contract that hosts and providers share |
| `crates/runtime` | Admission, sessions, and the entry point that ties requests to providers |
| `crates/providers/echo` | The ECHO provider |
| `crates/hosts/chorus-c` | The C ABI host adapter |
| `crates/integration` | End-to-end tests |
| `echo` | ECHO, fake inference that repeats a prompt back at a configurable pace. It needs no weights or GPU, and it depends on no other workspace crate |
| `bench/*` | Re-runnable benchmarks, each measuring one clean end-to-end flow. `delivery` is the first |
| `xtask` | The checks below |

ECHO stands for Exercises Contracts, Hosts, and Orchestration.

## Rules

- The crate graph has no cycles, dev-dependencies included. A provider crate never depends on `chorus-runtime`, and the runtime never depends on a provider crate.
- **Never halt the host.** The host thread runs the game. Nothing Chorus does on it blocks on another thread: no locks, joins, or channel receives. Cancelling, stopping, and dropping signal workers and return at once.
- The host owns every transcript. Engines send what each decode step wrote over a channel (ADR-003).
- Lints deny `unwrap`, `expect`, `panic`, `unsafe`, `as` casts, `print` macros, and wildcard enum matches. Every crate root opens with `#![cfg_attr(not(test), deny(unused_crate_dependencies))]`.

## Decision records

Records live in `docs/architecture/decisions/`. They are persuasive, and `docs/architecture/ARCHITECTURE.md` is binding. Agents may suggest a record but write one only with approval.

| ADR | Decision | Status |
|---|---|---|
| 000 | Rewrite GDLlama as Chorus | Accepted |
| 001 | Rewrite Chorus in Rust | Accepted |
| 002 | Validate as strongly as possible | Accepted |
| 003 | Deliver generation to hosts through transcripts | Accepted |
| 004 | Prebuilt logging | Accepted |
| 005 | Point dependencies toward domain contracts | Accepted |
| 006 | Express public generation configuration as caller intent | Accepted |
| 007 | Keep inference asynchronous and fence every request lifecycle | Accepted |
| 008 | Chorus serves multiple models | Draft |
| 009 | Sessions are explicit and bound to one engine | Accepted |
| 010 | The runtime budgets memory across engines | Draft |

## Checks

`cargo xtask` runs every CI check locally, in CI order:

| Command | Checks |
|---|---|
| `fmt`, `clippy`, `doc` | Formatting, lints with warnings denied, and rustdoc |
| `hooks` | Source files over 1,000 lines, bare `_ =>` match arms, and `unsafe` outside the boundary file |
| `graph` | Crate-graph cycles and the provider and runtime dependency rules |
| `header` | The C header matches what `cbindgen` generates |
| `test` | The workspace test suite |

A pre-commit hook (`git config core.hooksPath .githooks`) runs the `hooks` rules on staged files. Mutation testing runs through `cargo mutants` with `cargo nextest`.

## As an Egregore project

`chorus-rust` is a managed project. Its manifest uses the GitHub tracker, and its `TYPESAFE_API_KEY` lives in the `Triage` environment. The repository is private on a plan that cannot require status checks, so [[Merge rule]] cannot apply there, and auto-merge is the only gate review triage controls.

## See also

- [[Chorus]]
- [[chorus-llm]]
- [[Project manifest]]
- [[triage review]]
