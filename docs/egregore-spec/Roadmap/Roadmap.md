---
summary: The three implementation phases.
tags: [egregore/roadmap]
---
# Roadmap

1. **Phase 1: Core extraction and GitHub migration.**
   Rust CLI structure, label reconciliation, pattern matching, issue and review fixed rules, Jev HTTP client, GitHub REST and GraphQL client, `triage issue`, `triage review`, `sync`, `diagnose`, `tally`, SQLite ledger schema, centralized reusable workflows, skills moved into `skills/`, CI, rustdoc, and mutation assurance suite with local HTTP walking-skeleton tests, and `chorus-rust` migrated off Linear.
2. **Phase 2: Local daemon, universal hooks, and usage optimization.**
   `egregore run`, multi-project worktree management with shared `CARGO_TARGET_DIR`, Herdr (`hc`) orchestration, `egregore hook` (`start`, `guard`, `preflight`, `commit-msg`, `stop`), harness quota and cooldown tracking, schedule windows, tiered routing, the red-branch pause, `file`, and `open`.
3. **Phase 3: Closed loops, mending, and digest.**
   Debounced CI repair, the daemon's merge queue and conflict hand-over, `egregore report` and `/mend`, override detection and `egregore tally`, and the scheduled morning digest.

## See also

- [[Egregore]]
