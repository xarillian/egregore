---
summary: The six-crate workspace, the public repository, and the caller stub each GitHub repository carries.
tags: [egregore/architecture]
---
# Workspace and distribution

- **Single agentic monorepo:** The `egregore` repository is the primary home for shared agentic tooling, skills, and factory workflows. Machine dotfiles (`~/.agents`) hold only host-specific harness wiring, personal profiles, and symlinks into this repository.
- **Workspace architecture:** `egregore` is a Rust workspace of six crates whose dependency boundaries the compiler enforces, plus the standalone `oneironautics` crate:
  - `crates/domain`: pure domain types, `.agents/egregore.toml` config, guardrail matching, fixed triage rules, classifier scoring, Markdown summary rendering, and port traits.
  - `crates/engine`: orchestration workflows (triage, lints, hooks, authoring, the daemon pass, CI repair, snags, the digest, `sync`, and `diagnose`) depending only on `egregore-domain`.
  - `crates/adapters`: concrete implementations for GitHub and GitLab (`CodeForge` and `IssueTracker`), Linear (`IssueTracker`), Jev (`ClassifierBackend`), CLI harness voting (`ClassifierBackend`), local decision models through `chorus-decide` (`ClassifierBackend`), local git and rule execution, git worktrees, Herdr terminals, SQLite telemetry, Resend email, and sleep inhibition.
  - `crates/betterleaks`: the one `betterleaks` invocation that the [[Secret guard]] and the memory log's [[Secret masking]] in [[oneironautics]] share, so both find the same secrets.
  - `crates/cli`: the `egregore` CLI binary wiring concrete adapters from project configuration.
  - `crates/integration`: walking-skeleton integration tests against local HTTP servers, temporary git repositories, and SQLite.
  - `herdr/mods/egregore`: the Herdr app mod behind the [[Decision panes]]. The `egregore` binary embeds its files and `egregore start` installs them into Herdr.
  - [[oneironautics]]: a separate binary that logs agent session transcripts to SQLite, recalls them by keyword (FTS5) or by meaning (embeddings), and keeps pinned facts. It shares only `egregore-betterleaks` with the `egregore` crates.
- **Public repository:** `xarillian/egregore` is public so target repositories can call the centralized GitHub reusable workflow `review-triage.yml` through `workflow_call`.
- **Caller stub:** Each participating GitHub repository carries one caller workflow, `.github/workflows/egregore.yml`, pinned to an `egregore` ref (`--egregore-ref`, `main` by default). `egregore sync` writes and updates that file. On GitLab, `sync` reconciles labels only.

## See also

- [[Glossary]]
- [[Project boundary]]
- [[Shared skills]]
- [[sync, diagnose, brief, tally]]
