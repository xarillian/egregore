# Egregore

A single Rust binary (`egregore`) that turns tracker issues into merged pull requests across multiple repositories.

Each repo owns its definition of correctness (tests, lints, guardrails, classifiers). Egregore runs the delivery loop around them. Repos stay buildable and testable without Egregore installed. Egregore manages itself through the same pipeline.

See [the specification vault](docs/egregore-spec/Egregore.md) for the full spec on labels, manifests, the daemon loop, and the SQLite ledger.

## Pipeline

1. **Issue triage.** On GitHub, an issue's status is its stage. While `egregore run` is running, the daemon triages open issues in Todo (`egregore triage issue`) when a slot is free, and claims each one that passes by moving it to In progress. A failing issue gets `egregore:under-specified` and a comment listing what's missing, and moves to Backlog. Move it back to Todo to offer it again. Issues in Backlog are never triaged or dispatched. GitLab keeps its stage labels, and Linear keeps its workflow states.
2. **Dispatch.** `egregore run` polls configured repos (skipping blocked issues and red default branches), creates a worktree, and launches an agent in a Herdr terminal. The agent first checks whether the default branch already meets every acceptance criterion. When it does, `egregore resolve` closes the issue with `egregore:duplicate` and a comment showing where each criterion is met, and the agent writes no code.
3. **Hooks.** `egregore hook` blocks edits to guarded files, checks commit messages and PR descriptions, runs `.agents/lints/`, and runs `verify_cmd` before exit.
4. **Review and merge.** After CI, `egregore triage review` evaluates the PR with its review classifiers and lints, using rules from the *default branch*. The `egregore run` daemon merges it once it passes on a head built on the tip of the default branch. Approve the head commit to skip classifiers and lints.
5. **CI repair.** On CI failure, the daemon resumes an agent in the PR's worktree to fix it (up to 2 attempts per head commit by default).

Supports GitHub (default), GitLab, and Linear (workflow states replace labels). Triage defaults to Jev, with agent-harness voting and local models via `chorus-decide` as alternatives.

## Setup

Install from a checkout (requires the toolchain in `rust-toolchain.toml`):

```sh
cargo install --path crates/cli
```

`egregore update` later builds the head of `main` and installs it over the running binary. `egregore --version` names the commit a binary was built from.

To onboard a repo:

1. Add `.agents/egregore.toml`, `.agents/guardrails`, `.agents/protected`, and classifiers under `.agents/classifiers/{issues,review}/`. See [`.agents/`](.agents/) for an example. `.agents/lints/` is optional.
2. Run `egregore sync --repo <owner>/<repo>` to create labels, the ruleset that blocks merging while review triage holds a pull request, and `.github/workflows/egregore.yml`.
3. Add `TYPESAFE_API_KEY` to the repo's `Triage` GitHub Actions environment (or `[triage].environment`) if using Jev.
4. Verify with `egregore diagnose --repo <owner>/<repo>`.
5. Add the repo to `[[projects]]` in `~/.config/egregore/config.toml`.

**Tokens:** `GH_TOKEN`/`GITHUB_TOKEN`, or else `gh auth token` (GitHub), `GITLAB_TOKEN`/`GL_TOKEN` (GitLab), `LINEAR_API_KEY` (Linear).

## Commands

Run `egregore <command> --help` for flags.

| Command | Purpose |
|---|---|
| `triage issue` / `triage review` | Judge an issue or PR (`--dry-run` checks local changes without publishing). |
| `lint` | Check the working tree diff against `.agents/lints/`. |
| `run` / `status` | Start the daemon (`--once` for a single pass) / print live agents, stalled claims, queue order, and open factory PRs. |
| `hook` | Lifecycle hook handler for Claude Code, Antigravity, and Pi. |
| `file` / `open` | File a tracker issue / validate and open a PR. |
| `sync` / `diagnose` | Provision labels, merge rule, and workflow / verify repo config, secrets, merge rule, and local models. |
| `report` | Log agent friction and file a snag issue per `[snags]`. |
| `tally` / `brief` | Print override and hold rates / print or `--send` the morning digest from the ledger. |
| `update` | Install the head of `main` over the running binary. |

## Layout

- `crates/domain`: Types, manifest parsing, guardrails, triage rules, port traits (no HTTP/SQLite/CLI deps).
- `crates/engine`: Command workflows (depends only on `domain`).
- `crates/adapters`: GitHub, GitLab, Linear, Jev, harness voting, `chorus-decide`, git and worktrees, Herdr, SQLite, email.
- `crates/cli`: `egregore` binary and wiring.
- `crates/integration`: End-to-end tests against local HTTP servers, temp repos, and SQLite.
- `oneironautics`: Separate memory system binary that stores and searches agent transcripts and pinned facts in SQLite.
- `skills/`, `commands/`: Shared agent skills and slash commands.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo test --workspace --all-targets
cargo run --package egregore -- diagnose
```

See [AGENTS.md](AGENTS.md) for crate boundaries and engineering rules not enforced by the checks above.
