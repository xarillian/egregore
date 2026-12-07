# Egregore

Egregore is a software factory that turns tracker issues into merged pull requests across several repositories. A classifier decides whether each issue is ready for a coding agent. A daemon on the maintainer's machine gives ready issues to agents in separate worktrees. A second classifier decides whether each agent's pull request can merge without a human review. All of it ships as one Rust binary, `egregore`.

Each project keeps the rules that define correct code for that project: its tests, linters, guardrails, and classifiers. Egregore runs the delivery around those rules. That split lets anyone build and test a project without Egregore installed.

Egregore manages its own repository, so changes to Egregore go through the same triage as every other project.

[The specification](docs/SPEC.md) is the reference for labels, the project manifest, the daemon loop, and the ledger. Read it before you design or change a factory feature.

## How an issue becomes a merged pull request

An issue takes the following path through the factory:

1. A maintainer labels the issue `egregore:triage`. A GitHub Actions job runs `egregore triage issue`, which checks fixed rules and scores the issue with the project's issue classifiers. A passing issue moves to `egregore:implementation`. A failing issue moves to `egregore:under-specified` and gets one comment that lists what is missing.
2. The daemon (`egregore run`) collects ready issues from every configured project. It skips blocked issues and projects whose default branch fails CI. For each remaining issue, it picks a harness, model, and effort level, creates a worktree, and starts an agent in a Herdr terminal.
3. While the agent works, `egregore hook` blocks edits to guarded files and checks commit messages. Before the agent opens a pull request, the hook checks the description and runs the project's lints. Before the session ends, the hook runs the project's `verify_cmd`.
4. After CI finishes on the pull request, `egregore triage review` runs with the rules from the default branch, so a pull request cannot change the rules that judge it. It checks fixed rules and the review classifiers, posts a `Review triage` check, and turns on auto-merge when the check passes. To skip the classifiers, the maintainer approves the head commit or labels the pull request `egregore:bypass`.
5. If CI fails, the daemon waits for the failure to settle and then resumes an agent in the pull request's worktree to fix it. By default, the daemon makes at most two repair attempts per head commit.

Egregore records runs, triage verdicts, maintainer overrides, CI failures, and snags in a local SQLite ledger. `egregore tally` and the morning digest read from that ledger.

GitHub is the default forge and tracker. A project can use GitLab instead, or track issues in Linear, where workflow states take the place of the labels. Triage scores with Jev unless the project names another backend. The other backends are voting by agent harnesses such as Claude Code, or a local model that the machine runs through `chorus-decide`.

## Add a project

To bring a repository under the factory, do these steps in a checkout of that repository:

1. Add `.agents/egregore.toml`, `.agents/guardrails`, `.agents/protected`, and classifier files under `.agents/classifiers/issues/` and `.agents/classifiers/review/`. Lints under `.agents/lints/` are optional. The [`.agents/` directory of this repository](.agents/) is a working example.
2. Run `egregore sync --repo <owner>/<repo>` to create the labels and write the `.github/workflows/egregore.yml` caller workflow.
3. If the project triages with Jev, store `TYPESAFE_API_KEY` in the `Triage` GitHub Actions environment of the repository. If the manifest sets `[triage].environment`, use that environment instead.
4. Run `egregore diagnose --repo <owner>/<repo>` to check the manifest, guardrails, classifiers, lints, and secrets.
5. Add the repository to `[[projects]]` in `~/.config/egregore/config.toml` so that the daemon picks up its issues.

Commands that call a forge or tracker read the token from the environment. They read `GH_TOKEN` or `GITHUB_TOKEN` for GitHub, `GITLAB_TOKEN` or `GL_TOKEN` for GitLab, and `LINEAR_API_KEY` for Linear.

## Commands

The `egregore` binary has the following subcommands. Run `egregore <command> --help` for flags.

| Command | Purpose |
|---|---|
| `triage issue`, `triage review` | Judge an issue or a pull request. CI runs both. `triage review --dry-run` judges a local change and publishes nothing. |
| `lint` | Judge the working tree's diff against the project's lints in `.agents/lints/`. |
| `run` | Run the daemon. `--once` runs a single pass. |
| `hook` | Handle lifecycle hooks for Claude Code, Antigravity, and Pi. |
| `file` | File an issue in the configured tracker. |
| `open` | Check the pull request description and run the lints, then open the pull request. |
| `sync` | Create the labels and, on GitHub, write the caller workflow. |
| `diagnose` | Check a repository's configuration and secrets, and the machine's local models. |
| `report` | Record agent friction and file an issue where the project's `[snags]` table points. |
| `tally` | Print classifier override and hold rates from the ledger. |
| `brief` | Print the morning digest, or send it with `--send`. |

## Repository layout

The repository contains the following directories:

- `crates/domain`: domain types, manifest parsing, guardrail matching, triage rules, and the port traits. It has no HTTP, SQLite, or CLI dependencies.
- `crates/engine`: the workflows behind each command. It depends only on `crates/domain`.
- `crates/adapters`: implementations of the ports for GitHub, GitLab, Linear, Jev, harness voting, `chorus-decide`, git, worktrees, Herdr, the SQLite ledger, and email.
- `crates/cli`: the `egregore` binary, which parses arguments and connects adapters to the engine.
- `crates/integration`: end-to-end tests against local HTTP servers, temporary git repositories, and SQLite.
- `oneironautics`: a separate binary that stores agent session transcripts and pinned facts in SQLite and searches them by keyword or meaning.
- `skills/` and `commands/`: agent skills and slash commands that interactive and factory sessions share.

## Development

You need the Rust toolchain pinned in `rust-toolchain.toml`. To install the binary from a checkout, run `cargo install --path crates/cli`.

Run these checks before you commit:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo test --workspace --all-targets
cargo run --package egregore -- diagnose
```

[AGENTS.md](AGENTS.md) lists the crate boundaries and the engineering rules that the checks do not enforce.
