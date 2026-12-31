> 1. Quality of thought determines colour.
> 2. Nature of thought determines form.
> 3. Definiteness of thought determines clearness of outline.
>
> – *Thought-Forms, Annie Besant & C. W. Leadbeater*

# egregore

`egregore` is a platform for persistent agents.

Each repository owns its definition of correctness (tests, lints, guardrails, and classifiers). Egregore runs the delivery loop around them. Repositories stay buildable and testable without Egregore installed, and Egregore manages itself through the same pipeline.

See [the specification vault](docs/wiki/egregore.md) for the full spec on labels, manifests, the daemon loop, and the SQLite ledger.

## Pipeline

1. **Workspace launch.** Running bare `egregore` opens egregore's window with the paused daemon's interface. The paused daemon observes its projects but runs no pass, so it starts no servitor. Closing the window quits the daemon. On a machine without the window, the interface runs in a Herdr terminal. One of the interface's startup steps starts `egregore-aeon` in a pane beside it, in the same tab: to its right in a wide pane, below it in a tall one. The operator answers decisions, approvals, and spec reviews in the interface.
2. **Daemon polling.** `egregore daemon run` switches a standby daemon in Herdr to polling (or starts a foreground polling loop when no daemon terminal is live). `egregore daemon pause` returns the daemon to standby at once: it starts, merges, and sends nothing, and running agents finish their work. `egregore daemon stop` also asks each working servitor to end its turn, and `daemon run` tells them to continue.
3. **Issue triage.** On GitHub, an issue's status is its stage. While polling, the daemon triages open issues in `Todo` (`egregore triage issue`) when a slot is free, and claims each passing issue by moving it to `In progress`. Failing issues receive `egregore:under-specified`, a comment listing what is missing, and move to `Backlog`. GitLab uses stage labels, and Linear uses workflow states.
4. **Dispatch.** The daemon polls configured repositories (skipping blocked issues and red default branches), creates a worktree, and launches an agent in a Herdr terminal. The agent first checks whether the default branch already meets every acceptance criterion. When it does, `egregore issue resolve` closes the issue with `duplicate` and a comment showing where each criterion is met. With `[adversarial_review] enabled = true`, an agent on another harness reviews the change before its pull request opens.
5. **Hooks.** `egregore hook` blocks edits to guarded files, checks commit messages and pull request descriptions, runs `.agents/lints/`, and runs `verify_cmd` before exit.
6. **Review and merge.** After CI, `egregore triage review` judges the pull request with review classifiers, and `egregore triage lints` posts a `Lints` status, both reading the default branch. The daemon merges it once both pass on a head built on the tip of the default branch. Approving the head commit skips classifiers and lints.
7. **CI repair.** On a CI or lint failure, the daemon resumes an agent in the pull request's worktree to fix it (up to 2 attempts per head commit by default).

Supports GitHub (default), GitLab, and Linear. Triage defaults to Jev, with agent-harness voting and local models via `chorus-decide` as alternatives.

## Setup

Install from a checkout (requires the toolchain in `rust-toolchain.toml`):

```sh
cargo xtask install --root ~/.local
```

That installs `egregore`. The desktop window is a second binary, `egregore-ui` (see [`ui/`](ui/README.md) for what it needs), and the memory log is a third, `oneironautics`. Install the ones you want into the same root:

```sh
cargo install --locked --path ui --root ~/.local
cargo install --locked --path oneironautics --root ~/.local
```

From then on `cargo xtask install --root ~/.local` and `egregore update` update all of them, so they come from the same commit.

Agents run `egregore` commands by name from shells that read no interactive shell setup, so install into a directory on the login `PATH`, such as `~/.local/bin`. A `~/.cargo/bin` that only `~/.bashrc` adds is not enough.

Egregore gives Claude Code agents the code intelligence plugin of each language a repository uses (see `docs/wiki/Configuration/Agent environments.md`). This repository is Rust, so a machine that runs its agents needs two things:

- The `rust-analyzer-lsp@claude-plugins-official` plugin, installed in Claude Code. `claude plugin list` lists it.
- The `rust-analyzer` binary for the toolchain in `rust-toolchain.toml`. That toolchain installs only `rustfmt` and `clippy`, so run `cargo xtask setup` in the checkout, and again after the `channel` changes. It reports a `rust-analyzer` that does not work and prints the command that installs it.

`egregore update` builds the head of `main` and installs it over the running binary, and over an `oneironautics` or `egregore-ui` installed beside it. Each binary's `--version` prints the commit it was built from.

To onboard a repository:

1. Add `.agents/egregore.toml`, `.agents/guardrails`, `.agents/protected`, and classifiers under `.agents/classifiers/issues/` and `.agents/classifiers/review/`. See [`.agents/`](.agents/) for an example. `.agents/lints/` is optional.
2. Run `egregore sync --repo <owner>/<repo>` to create labels, the merge rule that blocks merging while review triage holds a pull request, and, for a project that runs review triage in CI, `.github/workflows/egregore.yml`.
3. Add `TYPESAFE_API_KEY` to the repository's `Triage` GitHub Actions environment (or `[triage].environment`) if using Jev.
4. Verify with `egregore diagnose --repo <owner>/<repo>`.
5. Add the repository as a `[projects."<owner>/<repo>"]` table with its `path` in `~/.config/egregore/config.toml`.

**Tokens:** Add each secret on the window's Config page, under Global > Keys. Or put it in `~/.config/egregore/secrets.env` (mode 600) as a value, an `op://` reference, or a `bw://` item, or export it, or store it in the keyring. Set only the ones the machine uses: `GH_TOKEN` for GitHub (else `gh auth token`), `GITLAB_TOKEN` for GitLab, and `LINEAR_API_KEY` for Linear. `identity = "servitor"` in `~/.config/egregore/config.toml` makes agents act as their own GitHub App and Linear app instead. See `docs/wiki/Architecture/Secrets.md`.

## Commands

Run `egregore <command> --help` for flags.

| Command | Purpose |
|---|---|
| `egregore` | Open egregore's window with the paused daemon's interface, and the aeon beside it. |
| `egregore daemon run` | Start polling and dispatching work, or resume a standby daemon in Herdr (`--once` for a single pass). |
| `egregore daemon pause` | Pause a running daemon. The pass in progress stops before its next step. |
| `egregore daemon stop` | Pause, and ask each working servitor to finish its step and end its turn. |
| `egregore daemon resume <agent>` | Tell one agent that was asked to stop to continue. |
| `egregore daemon end-cooldown <harness>` | End a harness's cooldown early, once its usage limit is gone. |
| `egregore daemon quit` | End the daemon process. Agents keep running. |
| `egregore status` | Print daemon state, live agents, stalled claims, queue order, and open factory pull requests. |
| `egregore graph` | Draw each project's dependency graph for Herdr, and open it in a Herdr tab with `--herdr`. |
| `egregore divine approval`, `ask`, `reply`, `post`, `list`, `show`, `verdict` | Ask for approvals and answers, put decisions on the operator's board, and read or rule on them. |
| `egregore state` | Query agents, pull requests, waits, faults, and changes with SQL (`--new` lists what changed since the last read). |
| `egregore issue create`, `resolve` | File a tracked issue, or close an already-solved issue as a duplicate. |
| `egregore pr open` | Validate body and lints, then open a pull request or merge request. |
| `egregore pr merge-default` | Merge the default branch inside a servitor's sandbox, around the guarded files. |
| `egregore spec submit`, `review`, `pending` | Submit, approve or deny, or list design specifications. |
| `egregore review request`, `submit`, `answer` | Request a review of a change by another agent, submit its report, or answer a finding. |
| `egregore triage issue`, `review`, `lints` | Judge an issue or pull request (`review --dry-run` checks local changes without publishing). |
| `egregore snag` | Log agent friction, and file it as an issue when `[snags] file_issues` is on. |
| `egregore lint` | Check the working tree diff against `.agents/lints/`. |
| `egregore sync` | Provision labels, merge rule, and CI workflow file. |
| `egregore diagnose` | Verify tools, credentials, config, merge rule, and local models. |
| `egregore template show` | Print the pull request, snag, or comment signature template in use, as a start for your own. |
| `egregore tally` | Print override and hold rates. |
| `egregore update` | Install the head of `main` over the running binary, and over `oneironautics` and `egregore-ui` where they are installed beside it. |

`hook` and `token` are hidden internal commands for agent lifecycle hooks and GitHub App git credentials.

## Layout

- `crates/foundation/`: Leaf crates that the other subsystems share, such as config, contracts, IPC, and test fixtures.
- `crates/harness/`: Stateless support for Claude Code, Antigravity, and pi, such as launch commands, hooks, and transcript parsers.
- `crates/divining/`: The message board, the ranked feed, and specs.
- `crates/swarm/`: Agents, slots, worktrees, sandboxes, and secrets.
- `crates/factory/`: Trackers, forges, classifiers, triage, and the issue and pull request workflows.
- `crates/interface/`: The daemon's terminal interface.
- `crates/client/`: Calls to the daemon's sockets, without SQLite.
- `crates/egregore/`: The `egregore` binary.
- `crates/integration/`: Integration tests that run the subsystems together.
- `oneironautics/`: The standalone memory log and its `memory.db`.
- `schemas/`: Generated JSON schemas for the config files, which link to them by URL.
- `xtask/`: Development commands behind `cargo xtask`, including the subsystem DAG check.
- `fuzz/`: Fuzz targets for the parsers of outside text, kept out of the workspace.
- `skills/`: Shared agent skills.

## Development

Development commands live in `cargo xtask`. Set up a new checkout first. `setup` turns on the git hooks and names each missing tool with the command that installs it:

```sh
cargo xtask setup
```

Before you push, run the same checks as the `CI` workflow:

```sh
cargo xtask check                        # every check, past failures
cargo xtask fuzz shell_command           # one target in fuzz/fuzz_targets/, on nightly
cargo xtask help                         # every development command, including each check by name
cargo run --package egregore -- diagnose # machine and factory configuration
```

`cargo xtask` runs cargo with `--locked`. After you change a dependency, run `cargo check` first to update `Cargo.lock`.

See [AGENTS.md](AGENTS.md) for crate boundaries and engineering rules not enforced by the checks above.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
