# Egregore specification

Egregore is a software factory for agent-driven development across multiple repositories on GitHub or GitLab. It replaces per-repo bash, `jq`, `yq`, and Python glue scripts with one compiled Rust binary (`egregore`).

## Boundary between projects and Egregore

Each project owns domain correctness, and Egregore owns delivery orchestration.

| Owner | Responsibility | Artifacts |
|---|---|---|
| Project repository | Domain correctness and safety checks | Test suite (`verify_cmd`), linters, domain static rules (`review_rules_cmd`, `guard_cmd`), `.agents/guardrails`, `.agents/protected`, `.agents/classifiers/`, `.agents/lints/`, `.agents/egregore.toml` |
| Egregore | Delivery orchestration and process quality | Issue and review triage runners, Jev client, guardrail enforcement, worktree lifecycle, harness scheduling, PR and commit formatting checks, CI self-repair, snag intake, SQLite ledger, email digest |

Keeping domain rules inside each repository ensures any contributor can build and verify the project without Egregore installed. Egregore invokes project checks through `.agents/egregore.toml` rather than hardcoding language rules.

## Distribution, monorepo boundary, and centralized workflows

- **Single agentic monorepo:** The `egregore` repository is the primary home for shared agentic tooling, skills, and factory workflows. Machine dotfiles (`~/.agents`) hold only host-specific harness wiring, personal profiles, and symlinks into this repository.
- **Workspace architecture:** `egregore` is a Rust workspace of five crates whose dependency boundaries the compiler enforces, plus the standalone `oneironautics` crate:
  - `crates/domain`: pure domain types, `.agents/egregore.toml` config, guardrail matching, fixed triage rules, classifier scoring, Markdown summary rendering, and port traits.
  - `crates/engine`: orchestration workflows (triage, lints, hooks, authoring, the daemon pass, CI repair, snags, the digest, `sync`, and `diagnose`) depending only on `egregore-domain`.
  - `crates/adapters`: concrete implementations for GitHub and GitLab (`CodeForge` and `IssueTracker`), Linear (`IssueTracker`), Jev (`ClassifierBackend`), CLI harness voting (`ClassifierBackend`), local decision models through `chorus-decide` (`ClassifierBackend`), local git and rule execution, git worktrees, Herdr terminals, SQLite telemetry, Resend email, and sleep inhibition.
  - `crates/cli`: the `egregore` CLI binary wiring concrete adapters from project configuration.
  - `crates/integration`: walking-skeleton integration tests against local HTTP servers, temporary git repositories, and SQLite.
  - `oneironautics`: a separate binary that logs agent session transcripts to SQLite, recalls them by keyword (FTS5) or by meaning (embeddings), and keeps pinned facts. It shares no code with the `egregore` crates.
- **Public repository:** `xarillian/egregore` is public so target repositories can call the centralized GitHub reusable workflows `issue-triage.yml` and `review-triage.yml` through `workflow_call`.
- **Caller stub:** Each participating GitHub repository carries one caller workflow, `.github/workflows/egregore.yml`, pinned to an `egregore` ref (`--egregore-ref`, `main` by default). `egregore sync` writes and updates that file. On GitLab, `sync` reconciles labels only.

## Shared skills

`skills/` is the canonical home for cross-project delivery and writing skills:

- `branch-standards`
- `commit-standards`
- `commune`
- `humanize`
- `humanize-technical`
- `implementation-flow`
- `mending`, which records friction with `egregore report`
- `pangram`
- `pr-authoring`
- `standup`
- `truesight`

`commands/` holds shared slash commands: `/mend` reviews recorded snags and proposes fixes, and `/test` builds a self-marking quiz from a source.

`~/.agents/skills` links to `skills/` so interactive sessions and factory-dispatched sessions read the same skill definitions.

## Forge and tracker contract

Egregore reads forge and tracker state directly: GitHub or GitLab for code, and GitHub, GitLab, or Linear for issues.

Every command that calls GitHub takes its token from `GH_TOKEN`, then `GITHUB_TOKEN`, then `gh auth token --hostname github.com`, and runs `gh` at most once per process. The daemon and the agents it launches find the token the same way, so neither needs a token variable when the machine has a `gh` login.

### Standardized labels

`egregore sync` creates and reconciles the following labels on every managed repository.

| Label | Scope | Meaning |
|---|---|---|
| `egregore:triage` | Issue | Maintainer offers the issue for readiness triage |
| `egregore:under-specified` | Issue | Issue failed readiness triage and holds feedback comments |
| `egregore:implementation` | Issue | Issue passed readiness triage and awaits pickup |
| `egregore:in-progress` | Issue | Issue is claimed by an active worktree and agent |
| `egregore:review` | Pull request | Maintainer requests review triage on an external PR or current head commit |
| `egregore:bypass` | Issue, pull request | Maintainer skips issue triage on an issue, or signs off the current head commit to bypass review triage on a pull request |
| `egregore:duplicate` | Issue | An implementing agent found the issue already solved on the default branch and closed it without new work. See [Already-solved issues](#already-solved-issues) |
| `egregore:awaiting-decision` | Issue | Issue has a pending decision waiting for the maintainer |
| `p0`, `p1`, `p2`, `p3` | Issue | Priority from urgent (`p0`) to low (`p3`). Unlabelled issues sort last |

### Native GitHub metadata

- **Issue types:** Code triage skips non-code GitHub Issue Types (`Decision`, `Research`).
- **Dependencies:** Pickup queries GitHub GraphQL `blockedBy` nodes and skips any issue with an open blocker. Issue triage names those blockers on an issue it passes, as described under `triage issue`.
- **Collapsible blocks:** `## Open` section parsing ends at the next Markdown heading, a line starting with `<details` (case-insensitive), or `+++`.
- **PR-to-issue linking:** Review triage extracts the linked issue from `Closes #N`, `Fixes #N`, or `Resolves #N` in the PR body, falling back to the branch name (`egregore/<n>-<slug>` or `feature/<n>-<slug>`).

## Per-project manifest

Each managed repository provides `.agents/egregore.toml` alongside `.agents/guardrails`, `.agents/protected`, and `.agents/classifiers/{issues,review}/*.yml`, and optionally `.agents/lints/*.yml`.

```toml
default_branch = "master"
verify_cmd = ["cargo", "xtask"]

# Optional deterministic diff rules run from the trusted default branch during review triage.
# Expected stdout: one JSON object per line, {"reason": "...", "findings": ["..."]}.
review_rules_cmd = ["cargo", "xtask", "holds"]

# Optional fast check the `guard` hook runs before each agent edit.
guard_cmd = ["cargo", "xtask", "guard"]

[forge]
kind = "github" # "github" | "gitlab"
# When kind = "gitlab", host is optional and defaults to https://gitlab.com:
# host = "https://gitlab.example.com"

[tracker]
kind = "github" # "github" | "gitlab" | "linear"
# When kind = "linear":
# team_key = "ENG"
# triage_state = "Queued"       # offered for issue triage
# ready_state = "Agent Queue"   # passed triage, where the daemon picks issues up
# claimed_state = "In Progress" # an agent is working on it
# not_ready_state = "Todo"      # failed triage, with a comment saying why
# The four states must all differ.
# project = "Factory"           # optional: only issues in this Linear project, looked up by name
# assignee = "viewer_or_null"   # optional: "any" (the default) | "viewer_or_null" (assigned to the credentials' user or to nobody)

[classifier]
# Naming a backend here beats the machine's [decision].default. Leaving it out lets the machine choose.
backend = "jev" # "jev" | "harness" | "local" | "none"
model = "jev-1.14.0"
# When backend = "harness":
# command = ["claude", "-p", "--output-format", "json"]
# samples = 3

[review]
max_diff_lines = 500 # 0 turns the size hold off; generated files and size_exclude paths do not count
# Optional. Paths whose lines max_diff_lines does not count. A list replaces the default, and [] counts every file.
# size_exclude = ["**/tests/", "crates/integration/", "**/*_test.rs", "**/tests.rs", "**/*.md"]
min_probability = 0.8
auto_merge = "squash" # how the daemon merges passing pull requests: "off" | "merge" | "squash" | "rebase"

[lint]
# Optional. Validated like [review].min_probability, defaulting to 0.8 whatever [review] says.
min_probability = 0.8
# Optional. Model that judges the lints when the project's own cannot be built or fails a call.
fallback = "none" # "none" (the default) | "local" (the machine's [decision].default)

[worktree]
shared_target_dir = true

[spec]
# Optional. When true, a spec agent writes a spec into each issue before an implementing agent starts.
enabled = false

[triage]
# GitHub Actions environment in this repository that holds TYPESAFE_API_KEY.
# `egregore sync` writes it into the caller stub. Defaults to "Triage".
environment = "Triage"

[snags]
# Where `egregore report` files issues for snags met in this repository.
target = "tracker" # "tracker" (this repository's own tracker, the default) | "ledger" (local only) | "github" | "linear"
# When target = "github":
# repo = "owner/repo"
# When target = "linear" (project is optional and names a project by its Linear name):
# team_key = "ENG"
# project = "Tech Debt"
```

## Local decision models

A machine can run triage with a decision model of its own instead of Jev. The models live in the optional `[decision]` table of `~/.config/egregore/config.toml`, so they never reach CI or another machine. Without that table nothing changes.

```toml
[decision]
default = "t-decision" # optional: "jev" or a name under [decision.models]

[decision.models.t-decision]
path = "/Users/me/models/T-Decision-1-4B-SystemOne-Q4_K_M.gguf" # required, absolute
command = ["chorus-decide"]                                      # optional, defaults to ["chorus-decide"]
```

A `--context-size N` in `command` sets the model's context window in tokens. Without one it uses `chorus-decide`'s default of 4096. A `--context-size` without a positive whole number after it is a configuration error.

The name `jev` is reserved for Jev, so no local model may take it. A triage run picks its classifier in this order:

1. `--decision-model <name>` on `egregore triage issue` or `egregore triage review`.
2. The manifest's `[classifier]`, when it names a `backend`.
3. The machine's `[decision].default`.
4. The manifest's `[classifier]` defaults, which mean Jev.

A name that is neither `jev` nor a configured model is a configuration error that lists the known names. CI has no machine config, so it always runs the manifest's classifier.

A project whose code must never reach Jev sets `backend = "local"`. Triage then runs `--decision-model <name>` when it names a model under `[decision.models]`, and otherwise the machine's `[decision].default`. A missing `[decision]` table, a missing default, a default of `jev`, `--decision-model jev`, or an unknown name is a configuration error, and triage never falls back to Jev. CI has no machine config, so triage of a local project fails there. A local project needs no `TYPESAFE_API_KEY`, and `egregore diagnose` fails its `local-backend` check unless the machine's default names a local model.

For each request Egregore runs `<command...> <path>`, writes the request as one JSON line to stdin, and closes stdin. `chorus-decide` loads the model, answers with one line, either `{"answers": {...}, "usage": {...}}` or `{"error": {"code": "...", "message": "..."}}`, and exits 0. A model that fails to load exits non-zero with the reason on stderr. An error line, a non-zero exit, output that is not a decision line, or a run longer than 300 seconds fails triage with a message naming the model. Triage feedback names the local model, and the review check reports it as `chorus:<name>`.

Each `chorus-decide` process loads a whole model, so Egregore runs one at a time on a machine, across every Egregore process:

- **Queue:** a request waits for its turn in a queue of lock files in `$XDG_STATE_HOME/egregore/decision-queue` (`~/.local/state/egregore/decision-queue` without `XDG_STATE_HOME`). Requests run in the order they asked, and the wait has no limit. The 300-second limit counts only from the request's turn. The operating system releases the turn of a process that dies, so a crashed caller never blocks the queue.
- **Context check:** before it queues, Egregore estimates the request's size at one token per three bytes of its JSON line, which errs high for the source diffs lints judge. A request estimated over the model's context window fails with a message naming both sizes, and no model starts.

## Decision-model lints

A lint is a rubric the decision model judges against the diff an agent's change makes. Lints are feedback for the implementing agent and never hold a pull request: agents may run them for early advice while they work, pull request creation shows their result without refusing the pull request, and review triage names a failing lint on its verdict for the agent to fix. A passing `verify_cmd` is the only local requirement for opening a pull request, so lints that cannot run locally never stop one.

- **Where they live:** `.agents/lints/*.yml`, one lint per file, named by its file stem. A lint has the shape of a review classifier (`instructions`, `criteria`, `merges_on`), and the review classifier loader validates it. A repository without the directory has no lints, while a directory with no `.yml` files is a configuration error.
- **Verdict:** a lint passes when the probabilities of its `merges_on` choices sum to at least `[lint].min_probability` (default `0.8`), as review triage decides a classifier.
- **What the model sees:** only `{"diff": ...}`, the unified diff from the merge base of the base ref and `HEAD` to the working tree's tracked files, without [generated files](#generated-files). Staged and unstaged edits count locally, while review triage judges the pull request's diff from its merge base to its head. Untracked files do not count.
- **How lints differ from review classifiers:** lints judge the diff alone, so they need no issue, pull request, or forge access, and they run before a pull request exists. Review classifiers judge a pull request against its linked issue at the end.
- **Model choice:** lints pick their decision model as triage does (`--decision-model`, then the manifest's `[classifier]`, then the machine's `[decision].default`), so a `backend = "local"` project never reaches Jev. A project whose backend is `none` cannot run lints. The model is only connected when there are lints and a non-empty diff, so a run with nothing to judge needs no credentials.
- **Fallback:** `[lint] fallback` decides what judges when the project's model cannot be built (a missing `TYPESAFE_API_KEY`, say) or a call to it fails (a network or server error). With `"none"`, the default, the lints cannot run. With `"local"`, the machine's `[decision].default` judges instead when it names a local model, and the tally names that model and the project model's error. A model that answers is final, so a failing lint never falls back. Nothing falls back when `--decision-model` names a model, when the manifest names no backend (the machine's default already judges), or when the backend is `local`, so a local project never reaches Jev. Fallback applies to `egregore lint` and preflight only. Review triage judges lints with the model it chose for its classifiers and never falls back.
- **Guardrails:** once `.agents/lints/` exists, `egregore diagnose` fails `guardrail-coverage` unless `.agents/guardrails` covers it, so an agent cannot weaken a lint that judges its change. The `lints` check in `egregore diagnose` validates every lint, passes a repository without lints, and fails lints in a project whose backend is `none`.
- **In review triage:** once the fixed rules pass, review triage judges the lints in the checkout it reads, which is the default branch in CI, so a pull request cannot weaken its own lint, and guardrails already hold a pull request that edits `.agents/lints/`. The lints judge the same diff the review classifiers see, with the same decision model, in a separate request that carries only the diff, against `[lint].min_probability` rather than `[review].min_probability`. A failing lint does not hold the change. The `Review triage` status description names it after the verdict and any hold reasons, as in `May merge on its own; lint:comments failed (restates; passing choices 0.57, needs 0.60)`, giving the lint, its score, and its floor, and the daemon's verdict handover (see `egregore run` under [CLI and daemon subcommands](#cli-and-daemon-subcommands)) sends that description to the implementing agent, which fixes what the lint names and pushes. Lint feedback comes last in the description, so the 140-character cut can drop a lint but never a hold reason. The job summary lists the lints in their own section after the classifiers, the dry run prints a `lint:<name>` line for each, and the ledger never lists a lint among the held classifiers. An invalid lint, or lints in a project whose backend is `none`, means triage cannot classify. The commit status holds the change and names the failure, as it does when the classifiers cannot run. A repository without lints makes no extra model call.

`egregore lint [--base <ref>] [--repo-path <path>] [--decision-model <name>] [--config <path>]` prints one line per lint, such as `[PASS] comments  clean; passing choices 0.93` or `[FAIL] comments  restates; passing choices 0.12, needs 0.80`, giving the model's top choice and the probability mass on the lint's passing (`merges_on`) choices, then a tally naming the model. `--base` defaults to the manifest's `default_branch`. A repository without lints or with an empty diff passes with a line saying so. Exit codes:

| Code | Meaning |
|---|---|
| `0` | Every lint passed, or there was nothing to judge |
| `1` | At least one lint failed |
| `2` | The lints could not run due to an invalid lint or manifest, a git error, no decision model, or a model failure with no fallback to judge instead. Stderr gives the reason and says that review triage in CI will judge the lints |

The `preflight` hook and `egregore open` run the same lints against `origin/<base branch>`, the base a pull request's review triage diffs from, after the PR body checks pass. Locally the lints are advisory and never refuse the pull request, whether a lint fails or the lints cannot run. Preflight allows it and prints a notice marked advisory, carrying each lint's line and the tally, with the pointer that review triage names a failing lint in its verdict for the agent to fix, when the model judged. When the lints could not run, it carries the reason and says that review triage in CI will judge the lints, without pointing back to another local run. Only the PR body checks refuse. No CI job runs the lints because a `pull_request` job would expose the decision-model key to workflow edits in the pull request, so review triage, which runs from the default branch's workflow definition and already holds the key, judges them instead.

## Generated files

A file is generated when `.gitattributes` marks it `gitlab-generated` or `linguist-generated`, set bare or to `true`. GitLab collapses such files in merge request diffs and GitHub's Linguist leaves them out of language statistics, and review triage and lints set them aside too.

- **Size:** generated files do not count toward `max_diff_lines`. When a change is over the limit anyway, the hold says how many generated files it left out, such as `changes 612 code lines (840 in all), over the limit of 500 (3 generated files not counted)`.
- **What the model sees:** review classifiers and lints judge the diff without generated files. A note after the diff names up to 20 of them and counts the rest, so the model knows the change regenerated code.
- **What still sees them:** guardrail and protected paths and `review_rules_cmd` judge every changed file, generated or not.
- **Whose attributes:** Egregore reads `.gitattributes` from the change's merge base, never from the change, so a change cannot mark its own files generated. GitLab likewise reads them from the default branch. Reading attributes from a commit needs git 2.40 or later.
- **Nothing to judge:** a working tree that changes only generated files gives `egregore lint` nothing to judge, and it passes.

## CLI and daemon subcommands

1. **`egregore triage issue <owner/repo> <number> [--decision-model <name>] [--config <path>]`**
   Runs on `egregore:triage` label events in GitHub Actions. Evaluates fixed rules (presence of `egregore:triage`, non-code `issueType` exclusion, empty `## Open` section), then scores `.agents/classifiers/issues/*.yml` with the chosen decision model, Jev by default (excluding bot and app comments so prior verdicts do not bias scoring). A classifier file may set its own `min_probability`, which replaces `[review].min_probability` for that classifier; `open_questions` sets 0.7. On pass, replaces `egregore:triage` (and `egregore:under-specified` if set) with `egregore:implementation`. Blockers never decide the verdict and never reach the decision model, but a passing issue with open blockers gets a feedback comment, built from the tracker's blocker list, that names each blocker and says the daemon starts the issue once they all close, because pickup waits for them. The comment replaces an earlier feedback comment on GitHub and GitLab, while Linear adds a new one as it does for a failed issue. A passing issue without open blockers gets no comment. On fail, replaces `egregore:triage` with `egregore:under-specified` and updates a single feedback comment listing failed checks and the model's top concern.

   On Linear, a pass moves the issue to `ready_state` and a fail moves it to `not_ready_state` with a comment saying why. With `assignee = "viewer_or_null"`, a pass on an unassigned issue also assigns it to Linear's viewer, the user the credentials belong to, in the same update. An issue with an assignee keeps it, and a failed issue stays unassigned. Triage reads the named issue whatever its project or assignee.

   **Skipping issue triage.** `egregore triage issue-label <owner/repo> <number> --label <name> --sender <login>` runs on the other issue label events the caller stub watches. The repository owner is the maintainer.

   - **The maintainer's `egregore:bypass`:** removes `egregore:bypass`, `egregore:triage`, and `egregore:under-specified`, adds `egregore:implementation`, and comments that the maintainer skipped issue triage.
   - **Anyone else's `egregore:bypass`:** removes that label and comments that only the maintainer skips issue triage. The issue's other labels stay.
   - **Anyone else's `egregore:implementation`:** removes it and comments that the issue goes through `egregore:triage`. The stub skips the maintainer's own `egregore:implementation`. Issue triage applies the label as `github-actions[bot]` with the workflow's `GITHUB_TOKEN`. GitHub starts no workflow for that event, and the gate would allow it anyway. Until the run removes the label, the daemon's [dispatch gating](#usage-optimization) keeps the issue from an agent.

   Skipping issue triage works on GitHub only for now: the GitLab and Linear trackers refuse `issue-label` with an error.

2. **`egregore triage review <owner/repo> --pr <number> [--dry-run] [--decision-model <name>] [--config <path>]`**
   Checks out the target repository's default branch so a PR cannot alter the rules, classifiers, lints, or guardrails judging it. Fast-paths to `success` when the maintainer approved the exact head SHA, or when `egregore:bypass` is on the PR and the maintainer added it most recently. The bypass lasts until the label is removed, so later commits merge without review. Otherwise enforces fixed rules (external PR requires post-push `egregore:review`, CI succeeded on head, code lines within `max_diff_lines`, no `.agents/guardrails` or `.agents/protected` edits, no model attribution in its commits or description, linked tracker issue present, and optional `review_rules_cmd` passes), runs the chosen decision model, Jev by default, against `.agents/classifiers/review/*.yml` and the [lints](#decision-model-lints) in `.agents/lints/*.yml`, posts the `Review triage` commit status on the head commit, and turns off the forge's auto-merge on a pull request it holds. It never turns auto-merge on: the daemon merges passing pull requests (see [Merging, branch updates, and conflicts](#merging-branch-updates-and-conflicts)), and turning it off on a hold keeps a pull request queued for auto-merge earlier from merging around the daemon. The status carries the verdict and its hold reasons in its 140-character description and links to the triage run, whose job summary holds the action-first summary: each hold reason, the classifier and lint scores, and how to override. Unlike a check run, which GitHub files into whichever check suite the commit already has and hides with that suite, a commit status always shows in the merge box.

   **Size count.** The size rule counts the lines a change adds or removes outside [generated files](#generated-files) and outside the paths `[review] size_exclude` lists, which by default are test and documentation files: `**/tests/`, `crates/integration/`, `**/*_test.rs`, `**/tests.rs`, and `**/*.md`. Rust's inline `#[cfg(test)]` modules still count as code. A file whose path the diff header does not give plainly, such as a quoted path, counts as code. The patterns use the `.agents/guardrails` syntax: an exact path, a `dir/` prefix, a leading `**/` for any depth, and `*` for any run of characters within one path component. There is no `?`, no `[...]`, and no `**` past the start. The hold gives both counts, such as `changes 1177 code lines (2196 in all), over the limit of 1500`. The classifiers and lints still judge the whole diff, tests included. `max_diff_lines = 0` turns the size hold off: review triage holds no change for its size, `size_exclude` has no effect, and the dry run and job summary say `Size limit off`. A missing key means 500 lines. With the hold off, a very large diff still goes to the classifiers.

   **What holds.** Review triage holds a pull request for the maintainer when an external author's push lacks `egregore:review`, CI has not passed, its code lines exceed a nonzero `max_diff_lines`, it changes guardrail or protected paths, it carries model attribution, it names no tracked issue, `review_rules_cmd` finds something, a review classifier (`diff`, `guardrail_enforcement`, `runtime_panics`, `secret_handling`, or `untrusted_execution`) holds it, or the classifiers cannot run, as when the diff is too large for the model. A failing lint never holds.

   **Stale runs.** The `workflow_run` trigger names the commit CI finished on. When that commit is no longer the head of an open pull request, because the pull request merged, closed, or took a newer push while CI ran, review triage posts no status, records nothing, prints `Review triage skipped: commit <sha> is no longer the head of an open pull request`, and exits `0`. The run for the newer head judges the pull request.

   `--dry-run` decides the same verdict and prints it in the lint format instead of publishing a commit status, comment, label, auto-merge change, or ledger row. It still fetches the pull request's refs into the checkout. It exits `0` when the change may merge on its own, `1` when triage holds it, and `2` when triage cannot run.

   Without `--pr` or `--head-sha`, the dry run reviews the working tree as if a pull request carried its change: everything since the merge base of `--base` (the manifest's `default_branch` by default) and `HEAD`, uncommitted edits to tracked files included, read by the same function `egregore lint` uses. It runs the fixed rules that need no pull request (`max_diff_lines`, guardrail and protected paths, model attribution in the commits and the description, `review_rules_cmd`, a named issue), the review classifiers, and the lints. The issue comes from `--issue`, or from the branch name or `--description <file>`, which stands in for the PR body. The dry run connects to the tracker only when a classifier reads that issue, so a change that names none is held without tracker credentials. Maintainer sign-off, CI, and the external-contributor label need a pull request, so the dry run skips them and says so, and the classifiers see an empty PR title. It chooses the decision model the way published triage does, so a `local` project never reaches Jev.

3. **`egregore run [--once] [--all]`**
   Local dispatch and cleanup daemon. The machine config (`~/.config/egregore/config.toml`, or `--config`) supplies harnesses, routing, schedule, and decision models wherever the daemon starts. The directory it starts in decides which projects it polls:

   - **Inside a project checkout**, the daemon polls that repository alone. A directory is inside a project when the root of its git checkout holds `.agents/egregore.toml`, and a worktree of the project counts. The project's settings come from the main checkout's `.agents/egregore.toml`, so a worktree's edits to its own manifest do not change the run. The slug and path come from the `[[projects]]` entry whose `path` is the main checkout, or else from the checkout's `origin` remote. A remote that names no `owner/repo` is an error that names the remote.
   - **Outside any project, or with `--all`**, the daemon polls the machine config's `[[projects]]` list.

   Nothing stops a daemon started inside a project from running beside an `--all` daemon, and then both poll that project.

   Each pass reads central resource mirrors concurrently across projects into an immutable `WorldSnapshot`, computes typed `WorldDiff` transitions against the prior persisted mirror state, runs pure reconcilers over `WorldView`, and executes primitive idempotent effects:
   - **Mirrors:** refresh live agent terminals, harness cooldowns, and each project's default-branch CI, open staged issues, closed unreleased issues, open pull requests (head CI, `Review triage` status, labels, description, mergeability, and whether a review thread is unresolved), the default branch tip and which clean merge candidates are built on it (read only when a candidate could merge or a pull request conflicts), pull requests closed since the prior pass cursor (with their descriptions), branch checkouts, managed worktrees (reusing PR state already read for matching branches), new comments on the pull requests and issues checked out locally, and the pull request under each open [stacked pull request](#stacked-pull-requests) the ledger recorded. See [Comment hand-over](#comment-hand-over). Loop mode runs with `ReadPolicy::BestEffort`, so a failing project slice logs its failure and remaining projects continue. `--once` runs with `ReadPolicy::Strict`, so a source read failure stops the pass and exits non-zero. Persisted mirror cursors advance per project only when that project finishes cleanly. The same save records the labels of each listed issue and open pull request and the state of each of the project's agent terminals in the ledger's `observed_watch` table, so the next pass can report what changed.
   - **Reconcilers:** pure functions returning idempotent `Intent` values without calling any forge, tracker, launcher, or SQLite store directly. Every message to an agent, from verdict handover, stall nudges to resting agents, stacked pull requests, branch-update notices, CI repair, conflict hand-over, and comment hand-over, goes out only once the agent has a [slot](#harness-slots), and the order below is the order free slots go in. Eleven default reconcilers run in order:
     1. Claim release removes `egregore:implementation` and `egregore:in-progress` from closed issues, once per close event, and leaves `egregore:duplicate` in place. Linear issues track stages via workflow state replaced on close, so none need release.
     2. Worktree cleanup removes clean, non-occupied worktrees whose pull requests merged or closed. It also removes the worktree of an issue an agent closed as [already solved](#already-solved-issues) when the branch has no pull request, the worktree is clean, the branch has no commits beyond `origin/<default_branch>`, and the resolution happened in the issue's current claim episode. The episode check keeps a reopened and reclaimed issue's fresh worktree, which reuses the branch name. When the daemon cannot read the resolution or compare the branch, it logs the failure and keeps that worktree. The removal line says the issue was closed as already solved.
     3. Stall watch nudges an agent that stopped doing what its stage expects, and stops it when the nudge does not help. See [Stall watch](#stall-watch).
     4. Stacked pull requests records each factory pull request built on another open factory pull request's branch. When the pull request underneath merges, it moves the stacked pull request onto the merged pull request's base and tells the agent. When the pull request underneath closes unmerged, it only tells the agent. See [Stacked pull requests](#stacked-pull-requests).
     5. Issue return moves the stage labels of the open issue a pull request closes, found from a `Closes #N` keyword in its description or else its branch name. When the pull request closes without merging, issue return removes `egregore:in-progress` and adds `egregore:implementation`, so dispatch picks the issue up again. It adds nothing when the issue also carries `egregore:triage` or `egregore:under-specified`, and it skips an issue that a merged pull request in the same batch closes. When a pull request whose close returned its issue reopens while the issue is still at `egregore:implementation`, issue return swaps the labels back, and dispatch launches no agent on the issue in that pass. Each move happens once per close or reopen, across daemon restarts too. Linear issues keep their workflow states, which already follow the pull request.
     6. Merge queue merges the oldest passing pull request built on the default branch tip, or brings the tip into the oldest factory pull request behind it, and tells the agent once the updated head shows. See [Merging, branch updates, and conflicts](#merging-branch-updates-and-conflicts).
     7. CI repair resumes agents on open pull requests whose CI failure has settled. See [Closed-loop CI repair](#closed-loop-ci-repair).
     8. Conflict hand-over gives each factory pull request that conflicts with the default branch to its agent. See [Merging, branch updates, and conflicts](#merging-branch-updates-and-conflicts).
     9. Comment hand-over gives each new comment on a pull request or issue to the agent working on it. See [Comment hand-over](#comment-hand-over). It runs before spec handover so pull request work takes free slots first. It holds back comments on an issue whose spec awaits handover, so they reach the implementing agent that spec handover starts instead of waking the finished spec agent.
     10. Spec handover starts an implementing agent for each issue whose spec was submitted in its current claim episode. See [Spec stage](#spec-stage).
     11. Dispatch records red-branch pauses and routes ready, unblocked issues in green projects to `(harness, model, effort)`, launching agents and claiming issues (`egregore:in-progress` or the Linear `claimed_state`). In a project with `[spec] enabled = true`, the agent it launches is a spec agent.

        On Linear, the daemon picks up issues from the manifest's `team_key`. A `[tracker] project` narrows that to one Linear project, and `assignee = "viewer_or_null"` to issues assigned to the viewer or to nobody. Both filters apply to every stage the daemon lists, so an issue someone else takes after an agent claimed it drops out of the daemon's view and `egregore status`. A project that matches no Linear project, or more than one, fails the listing instead of leaving the queue empty. Issues egregore files on this tracker, such as snags with `target = "tracker"`, join the configured project.
   - **Executor:** applies primitive effects in order, updating an in-pass `PassOverlay` rather than mutating `WorldSnapshot`. Recorded effect keys in SQLite prevent duplicate execution for the same event, including after a daemon restart. A rate-limited launch records a harness cooldown for `default_cooldown_minutes` (default `30`) and re-evaluates only the active reconciler. When an effect call fails for one project, the executor logs the failure, skips that reconciler's remaining intents for that project, and leaves other projects and reconcilers running.
   - **Verdict handover:** for each open PR whose `Review triage` status differs from the last one handed over for that head, sends it with `hc send` to the idle or done agent terminal working in the innermost checkout of the PR's head branch, and records the handed-over verdict in SQLite. It runs before the reconcilers, so its messages take free slots first. A busy agent receives the message on a later pass, and a message for an idle agent waits for a slot on its harness. An agent in `error` or a checkout without an agent receives none. In loop mode, a failure on one project logs a skipped handover and holds that project's mirror cursors without stopping other projects.

   After each pass, the daemon logs each ready issue left undispatched with why it waits (named open blockers, a red default branch, the project's `max_concurrent` cap, or no free harness slot). It holds a sleep inhibitor while agent runs are active and sends the morning digest when it is due. Between passes it waits `poll_interval_secs` (default `300`).

   Startup validates the machine config, project manifests, required forge and tracker tokens, SQLite ledger, and daemon log before entering the loop. Once in loop mode, pass, sleep inhibitor, digest, wait, and log errors do not stop the daemon. On a global pass error, the daemon logs the failure (writing to stderr if the log itself fails), reconciles the sleep inhibitor against live terminals when `hc` responds or leaves it unchanged when `hc` fails, skips the digest for that pass, and waits for the next pass. A failed digest leaves the cursor unchanged so the next pass in `[digest].hour` retries it. A failed wait still sleeps out the remaining poll interval. With `--once`, any pass, sleep inhibitor, digest, or log error exits non-zero.

   The daemon appends each event as one line to `$XDG_STATE_HOME/egregore/daemon.log`, or `~/.local/state/egregore/daemon.log` when `XDG_STATE_HOME` is unset. Each line starts with the local time in RFC 3339 form with its UTC offset. No line in the file is blank or indented, so it stays easy to grep. Egregore never rotates the log.

   The console on stdout shows the same events laid out by pass. Each pass is a block whose header is the pass's start time and the line naming the projects it polls. Every later event in the pass sits on its own line under the header, indented two spaces, and the pass summary puts each of its sentences on its own line. Lines wrap at 100 columns with continuation lines indented four spaces. A single word longer than the room left, such as a URL, takes a line of its own and may run past 100 columns. A blank line closes the block. An event outside a pass, such as one from `egregore spec submit`, prints unindented after its time.

   Before it acts, a pass logs each change it observed since the previous pass, whether or not a reconciler acts on it. It watches open issues at an egregore stage, open pull requests, and the project's agent terminals, and logs these changes in this order:
   - A label added to or removed from an issue or pull request, naming who changed it when the forge reports it. GitHub reports who changed a label. GitLab and Linear do not.
   - An issue that is no longer listed among open egregore issues, because it closed or lost its last stage label.
   - A CI result that changed on a pull request head.
   - A `Review triage` verdict that changed on a pull request head.
   - An agent terminal that went idle, done, or into error.

   Changes the daemon makes itself, such as a claim's relabelling, appear on the next pass like any other. New comments get no observed-change line, because comment hand-over already logs each one once, as handed to its agent or skipped. The first pass after the `observed_watch` table holds no row for a project records what it sees and logs no observed changes.

   After the observed changes, each agent launch, spec submission or block, issue resolve, spec handover, stall nudge, stalled agent stopped, CI repair, verdict handed to an agent, comments handed to an agent, skipped comment, pull request base change, stacked hand-over, merge, branch update, merge or update left for the next pass, branch-update notice, conflict hand-over, worktree removal, issue claim, issue release, issue relabel after a pull request closes or reopens, red-branch pause, rate limit, skipped reconciler or verdict handover, message held for a slot, waiting issue, Herdr tab left unnamed at launch or named on a later pass, and best-effort source failure gets a line naming what it acted on and why. The pass closes with `Pass complete` or `Pass failed`. `Pass complete` gives the counts and the duration, then each project's outlook, then the next pass time. The outlook lists the ready issues in queue order with their dispatch outlook or wait reason, the agents by stage (spec, implement, then repair) with the issue or pull request each works on and its state, and the open factory pull requests with their CI and `Review triage` state. A project with none of these gets a sentence saying that nothing is queued or in flight. `Pass failed` ends with `Next pass by <time>.` in loop mode and `Stopping.` with `--once`.

   **`egregore status [--all] [--config <path>] [--ledger <path>]`** chooses its projects by the same rules as `egregore run`, then refreshes the central mirrors with `ResourceSet::STATUS` (skipping closed issues, comments, and closed pull requests) without advancing mirror cursors or touching `daemon.log`. It prints each harness's slots with the agents holding them and whether the harness cools down. For each project it prints the default branch CI status, live agent terminals with model, elapsed activity, and whether each holds a slot or what it waits on (an agent the stall watch judges stalled ends its line with `stalled:` or `nudged <time> ago:` and what the daemon saw), the messages held for a slot with how long each has waited, issues awaiting a decision, stalled claims with unpushed local commits, queued issues with dispatch outlooks or wait reasons, and open factory pull requests with CI and `Review triage` verdicts. An issue whose spec agent runs shows as being specced, and a CI repair agent shows the pull request it works on. Failed calls print to stderr.

   Agent terminals carry `egregore.repo`, `egregore.harness`, `egregore.model`, and `egregore.stage` labels. `egregore.stage` is `spec`, `implement`, or `repair`. Spec and implementing agents also carry `egregore.issue` with the issue they work on. A repair agent carries `egregore.pull_request` with its pull request number instead. On GitLab, where merge requests and issues share numbers, a repair agent on !47 is never taken for the agent of #47.

   Herdr's agent list shows two lines for each agent. The first line is the terminal title, which egregore sets to the agent's heading. A spec or implementing agent's heading is its issue key in parentheses and its issue title, such as `(#86) <title>` on GitHub and GitLab or `(VCM-123) <title>` on Linear. A repair agent's heading is `(PR #22) <pull request title>`. Each harness takes the heading differently:
   - Claude Code takes it as the session name with `--name`.
   - Antigravity takes a `title` command in `--settings` that prints it.
   - pi loads an extension with `-e` and takes the heading with `--egregore-heading`. Egregore writes the extension to `$XDG_STATE_HOME/egregore/pi/heading.ts`, or `~/.local/state/egregore/pi/heading.ts` when `XDG_STATE_HOME` is unset.

   The second line is the Herdr space and the tab name, such as `egregore - hndvrycm`. When the daemon runs inside a Herdr space, each agent joins that space in a new tab. Its terminal carries `herdr.space` and a `herdr.tab` id that the daemon picks, `tb-egregore-<sigil>-<launch time in milliseconds>`. Once the agent reaches `working`, the daemon names the tab with the agent's servitor sigil, the terminal name, through `herdr-app do tab.rename`. `herdr-app` talks only to an open Herdr window and never opens one, so a launch never depends on the app. When the app is closed, the daemon logs that the tab is not named yet. Every later pass lists the app's tabs with `herdr-app ls` and names each agent tab that still has Herdr's positional name, a name made only of digits. A tab name that someone typed stays as it is. A daemon outside a Herdr space adds neither label, and its agents do not appear in Herdr.

4. **`egregore hook <claude|antigravity|pi> <start|guard|preflight|commit-msg|stop>`**
   Uniform hook handler for supported agent harnesses:
   - `start` points `core.hooksPath` at `.githooks` when that directory exists.
   - `guard` refuses edits to paths that `.agents/guardrails` lists, then runs the optional `guard_cmd`.
   - `commit-msg` validates Conventional Commits and refuses model attribution, naming each offending line. Model attribution is a "Generated by" or "Generated with" line, or a `Co-Authored-By:` trailer naming a model, its vendor, or a coding agent, such as the `Co-Authored-By: Claude <noreply@anthropic.com>` trailer Claude Code writes. A trailer crediting a person passes.
   - `preflight` validates the PR description against `pr-authoring`, `humanize`, and `humanize-technical` rules, refuses the model attribution `commit-msg` refuses outside code blocks and code spans, and then shows the advisory lint results. Lints never refuse the pull request here and never hold it in review triage.
   - `stop` runs `verify_cmd` when the worktree changed since the last passing run.

5. **`egregore file` and `egregore open`**
   `file` creates an issue in the configured tracker with a title, a body file, and optional priority label, issue type, and extra labels. It adds `egregore:triage` only with `--triage`, so follow-ups that coding agents file wait for the maintainer. `open` runs the `preflight` body checks and the advisory lints locally, then opens the pull request on the forge.

6. **`egregore report`**
   Records tool failures, stale documentation, host quirks, and workflow friction in SQLite. See [Self-repair and self-improvement loops](#self-repair-and-self-improvement-loops). `report` files a new snag where the `[snags]` table of the reporting checkout points (`--project`, the current directory by default). A checkout without `.agents/egregore.toml` keeps its snags in the local ledger, so a private repository's friction never reaches a public tracker by default.

7. **`egregore lint [--base <ref>] [--repo-path <path>] [--decision-model <name>] [--config <path>]`**
   Judges the working tree's diff against `.agents/lints/*.yml`. See [Decision-model lints](#decision-model-lints).

8. **`egregore sync`, `egregore diagnose`, `egregore brief`, and `egregore tally`**
   `sync` reconciles labels, the GitHub caller stub, and the [merge rule](#merge-rule). `diagnose` checks the manifest, reports the review size limit (`off` when `max_diff_lines = 0`), checks the guardrails and whether they cover the protected list, classifiers, lints, manifest, and CI entry point, the classifiers and lints themselves, the triage secrets in the repository's triage environment and the merge rule (with `--repo`), where the GitHub token comes from (never the token itself), and each local decision model's file and command. `brief` builds or sends the morning digest. `tally` prints tuning metrics from the ledger.

9. **`egregore spec submit <issue> (--file <path> | --blocked "<reason>") [--repo-path <path>] [--ledger <path>]`**
   A spec agent runs this in its worktree. See [Spec stage](#spec-stage). `--file` writes the file's Markdown into a collapsed Spec section at the bottom of the issue description. It records the submission in the ledger against the repository, the issue, its current claim episode, and the commit that `origin/<default_branch>` points to in the checkout. `--blocked` writes no spec. It moves the issue to `egregore:under-specified` (Linear's `not_ready_state`) and comments the reason, signed with the agent's marker so comment hand-over skips it. Either way the command writes a line to `daemon.log`. It refuses an issue the daemon never claimed.

10. **`egregore resolve <issue> --file <path> [--repo-path <path>] [--ledger <path>]`**
   An implementing agent runs this in its worktree instead of implementing an issue the default branch already solves. See [Already-solved issues](#already-solved-issues). It posts the file's Markdown as a comment, adds `egregore:duplicate`, and closes the issue. The comment goes first and the close last, so a failure partway leaves the issue open.

   - **GitHub:** posts a new comment, adds the label, and closes the issue with the reason `completed`.
   - **GitLab:** posts a note, then adds the label and closes the issue in one update.
   - **Linear:** moves the issue to its team's first workflow state of type `completed`, adding the label in the same update and keeping the issue's other labels. It reuses an `egregore:duplicate` label on the issue's team or the workspace, and creates one on the team when neither has it, because `egregore sync` never reaches Linear. A team without a completed state is an error, and the command writes nothing.

   It refuses an empty comment and an issue the daemon never claimed. It records the resolution in the ledger against the repository, the issue, its current claim episode, and the worktree's branch, and writes a line to `daemon.log`.

11. **`egregore ask`, `egregore decisions`, and `egregore answer`**
   Agents ask the maintainer for decisions through `egregore ask <issue> --question <text> --option <text> --option <text>... --recommendation <text> [--context <text>] [--repo-path <path>] [--ledger <path>]`. It requires `HC_TERMINAL_ID`, records the pending decision in the ledger with the project, issue, asking terminal, and timestamp, prints the decision ID, and returns immediately without waiting. Running outside an `hc` terminal fails.

   `egregore decisions [--all] [--ledger <path>]` lists pending decisions oldest first, one line each with ID, project, issue, age, and question (`--all` includes answered decisions and their answers). `egregore decisions show <id> [--ledger <path>]` prints one decision in full.

   `egregore answer <id> <text> [--repo-path <path>] [--config <path>] [--ledger <path>]` records the answer and its timestamp, then sends one message with the decision ID, question, and answer to the asking terminal with `hc send`. If that terminal is gone, the command keeps the answer, marks the decision undelivered, and reports that outcome. Answering an already-answered decision fails and names when it was answered.

   While an issue has at least one pending decision, its tracker carries `egregore:awaiting-decision`. The first pending decision adds the label and the last answered decision removes it on GitHub, GitLab, and Linear (where the adapter creates the team label on first use without changing workflow state).

12. **`egregore update`**
   Queries `origin/main` in `xarillian/egregore` via `git ls-remote`, compares it against the commit embedded in `egregore --version`, and runs `cargo install --locked --force --git ... --rev <commit> --root <root> egregore` over the running binary when a newer commit exists. Requires the running binary to live under a `bin/` directory.

### Merge rule

GitHub blocks a merge while review triage does not pass, for everyone except the maintainer.

Agents never merge their own pull requests, whatever their harness. The daemon merges a pull request once review triage passes it on a head built on the default branch tip, by the method `[review] auto_merge` names. See [Merging, branch updates, and conflicts](#merging-branch-updates-and-conflicts). The maintainer merges by hand, past a hold too.

- **The rule:** a ruleset that applies to the default branch requires the `Review triage` status from GitHub Actions. Pinning the check to the GitHub Actions app means a status that anyone else posts under the same name, an agent with a token included, does not satisfy it.
- **The bypass:** the repository admin role is the only bypass actor, with `pull_request` mode, so the maintainer can merge a pull request past a hold without gaining direct pushes to the branch. Approving the head commit or adding `egregore:bypass` still turns the status to `success` without a bypass.
- **`egregore sync`:** adds the required check and the admin bypass to the first of the repository's own rulesets that applies to the default branch, replacing a `Review triage` check that is not pinned to GitHub Actions and keeping every other rule and bypass actor. Without such a ruleset it creates `Require review triage` on the default branch. Sync leaves a ruleset that already blocks merges unchanged. `--labels-only` and GitLab skip the rule.
- **`egregore diagnose`:** the `merge-rule` check fails when no ruleset on the default branch requires `Review triage` from GitHub Actions, or when anyone other than the repository admin role can bypass every ruleset that does. It skips when the forge cannot be read, such as without `--repo` or with a token that cannot see a ruleset's bypass actors.

## Usage optimization

- **Quota and rate-limit circuit breakers:** Track active slots, rate-limit errors, and cooldown deadlines per harness in SQLite. When one harness hits a cap, dispatch shifts eligible work to remaining harnesses instead of retrying the blocked harness.
- **Schedule windows:** Each harness in `~/.config/egregore/config.toml` has `daytime_slots` and `nighttime_slots`. `[schedule]` sets daytime from `daytime_start_hour` (default `8`) to `daytime_end_hour` (default `22`) in `America/Regina`, so the daemon can keep headroom during interactive work and drain queued work overnight. `max_concurrent` on a project caps its parallel runs. [Harness slots](#harness-slots) says which agents hold the slots.
- **Complexity-tiered routing:** Routing rules map `(repo, issue_type, label)` to `(harness, model, effort)` so `Docs` and small `Enhancement` issues use lighter tiers while `Feature` and `Bug` work receive frontier capacity.
- **Dispatch gating:** Event-driven issue triage rejects under-specified issues before local dispatch. The red-branch pause stops dispatch to a repository while its default branch CI is failing. On GitHub, the daemon skips an issue unless the repository owner or issue triage (`github-actions[bot]`) last applied its `egregore:implementation`, and logs a `Skipped` line naming who did. The issue-label gate also removes such a label, but only once its workflow run starts. GitLab and Linear do not report who marked an issue ready, so the daemon dispatches their ready issues as before.
- **Stall windows:** Each harness has `stall_minutes` (default `30`, never `0`), the time its agents may go without the step their stage expects before the [stall watch](#stall-watch) nudges them, and again after the nudge before it stops them. A stopped agent frees its slot and no longer holds the sleep inhibitor.
- **Shared build cache:** When `[worktree].shared_target_dir` is enabled, `egregore` sets `CARGO_TARGET_DIR` to a per-repository shared directory so new worktrees reuse compiled artifacts.

## Harness slots

The daemon decides which of its agents hold a slot on their harness, so an agent waiting on someone else does not keep a ready issue from starting.

- **Holding a slot:** an agent the daemon launched, a terminal with `egregore.harness`, holds one slot on its harness while it works, and from the moment the daemon messages it in a pass. An idle, done, or errored agent holds none. Its terminal stays alive and its issue stays claimed.
- **Waiting agents:** an implementing or repair agent that is idle or done while its branch has an open pull request waits on something outside its control:
  - CI, while the head's CI runs, or after it failed with repair attempts left, since the daemon's repair follows once the failure settles.
  - Review triage, until it posts a verdict other than `pending`.
  - The maintainer, once review triage reaches a final verdict, or once CI failed with no repair attempts left.

  The kickoff, CI repair, and comment prompts tell an agent to end its turn once it has pushed instead of watching CI, so that it gives up its slot. A spec agent, or an agent without an open pull request, holds no slot either, but it is idle rather than waiting.
- **A slot before every message:** before verdict handover, a stall nudge, a stacked pull request message, a branch-update notice, a CI repair message, a conflict hand-over, or comment hand-over wakes an idle agent with `hc send`, the daemon grants the agent a slot on its own harness. The grant needs a free slot under the harness's limit for the hour, a harness that is not cooling down, and room under the project's `max_concurrent`. Without all three, the daemon holds the message. It sends nothing, records nothing in the ledger, and logs a `Held a message` line naming the terminal, what the message is about, and why it waits. The next pass finds the same work and tries again, so a held CI repair or conflict hand-over costs no attempt from `max_ci_repair_attempts`, and held comments keep the comment cursor from passing them. A held message never turns into a launch, because its agent is still alive in the checkout. The ledger's `held_messages` table keeps the messages held in the latest pass, each with the time it was first held, for `egregore status`.
- **Order:** when slots are short, each pass hands them out in this order:
  1. verdict handover
  2. stall nudges to resting agents
  3. stacked pull request messages
  4. branch-update notices
  5. CI repair messages and launches
  6. conflict hand-over messages and launches
  7. comment hand-over messages and launches
  8. spec handovers
  9. new issues in queue order, by priority and then age

  Tiers 1 and 3 to 7 are agents with work on an open pull request. Comments on an issue whose branch has no pull request yet share the comment tier. The merge queue's merges and branch updates wake no agent and take no slot. Harnesses are not interchangeable for a message, so a ready issue can still start on another harness with room while a message waits.
- **Agents outside the daemon:** a terminal without `egregore.harness`, such as the maintainer's own agent in the main checkout, holds no slot, and messages to it go out without a grant. So do messages to an agent whose harness has left the config. A maintainer who types into an idle agent's terminal wakes it without a grant, and the harness can run over its limit until that agent stops. Meanwhile the daemon holds messages and dispatch for that harness.
- **Sleep:** the sleep inhibitor counts the same agents, the working ones, so a waiting agent's terminal keeps no machine awake.

## Closed-loop CI repair

Egregore repairs failing factory PRs without interrupting active runs or fighting in-flight CI. For each open PR with a failed workflow on its current head, the daemon acts only when all of these hold:

1. The failed workflow is not `Review triage`.
2. No newer run of that workflow has started on the PR.
3. The failure is older than `ci_repair_delay_minutes` (default `10`).
4. No agent terminal is busy in the innermost checkout of the PR's head branch (a managed worktree, the main checkout, or another linked checkout).
5. Fewer than `max_ci_repair_attempts` (default `2`) repairs have run for that head.

When an idle or done agent terminal sits in that checkout, the daemon sends it a message with `hc send` naming the pull request, head SHA, failing workflow, and failed run URL, without launching a new agent. The message waits for a later pass while the agent's harness has no [slot](#harness-slots) to give. When no live agent sits in that checkout, or only a plain shell or errored terminal sits there, the daemon launches a repair agent in the existing checkout of the head branch. It creates a new `pr-<number>` worktree only when the head branch is not checked out anywhere.

Both messages and launches count toward `max_ci_repair_attempts` for that head SHA in SQLite. A held message counts as no attempt. Once attempts run out, the daemon stops repairing that head.

## Merging, branch updates, and conflicts

The daemon merges passing pull requests itself, one step per project per pass. Only the daemon sees every open pull request in a project, so it can order them, and it checks that a head contains the default branch tip without relying on forge settings. Nothing merges while the daemon is off.

- **Candidates:** an open pull request is a merge candidate when it targets the default branch, its current head carries a `Review triage` status of `success` and passing CI (every workflow's latest run on the head passed and none is still running), and none of its review threads is unresolved. The daemon checks CI itself because `egregore:bypass` passes review triage without looking at CI, and the maintainer's token, which the daemon merges with, can bypass the ruleset's required checks. `[review] auto_merge` names the merge method, and `"off"` stops the daemon merging or updating anything in that project.
- **One step per pass:** the merge queue acts on the lowest-numbered candidate the forge reports as mergeable whose head already contains the default branch tip, or that is a factory pull request (its head branch has a managed worktree). A candidate whose mergeability the forge has not computed yet waits a pass, as do a conflicting one, an external one behind the tip, one the forge would refuse until the maintainer acts (a draft, or a GitLab merge request missing an approval), and one whose branch update to the current tip the forge has yet to apply. None of them holds back the rest. An update that never lands is tried again once the tip moves. While default-branch CI is red, the queue merges and updates nothing in that project.
- **Merge:** the daemon merges a candidate whose head contains the tip, naming the head SHA, so the forge refuses the merge when the branch moved after the pass read it. A refused merge waits for a later pass.
- **Branch update:** a factory candidate behind the tip gets the default branch brought in through the forge. GitHub's `update-branch` merges it in, guarded by `expected_head_sha`. GitLab rebases the merge request, which rewrites its branch. The candidate does not merge in that pass, since its new head needs CI and `Review triage` first. Once a later pass shows the new head, the daemon tells the implementing agent once, with `hc send`, naming the pull request and its old and new head SHA, and tells it how to pull before it pushes again: `git pull --no-rebase` after GitHub's merge, and `git pull --rebase` after GitLab's rebase, since merging a rewritten branch would duplicate every rebased commit. A busy agent hears on a later pass, and so does an idle agent whose harness has no [slot](#harness-slots) to give. With no live agent, the daemon sends nothing.
- **Conflicts:** when the forge reports an open factory pull request on the default branch as conflicting (GitHub `mergeable` of `CONFLICTING`, GitLab `has_conflicts`), the daemon hands the conflict to the implementing agent the way [CI repair](#closed-loop-ci-repair) hands over a failure: it messages an idle or done agent once it has a [slot](#harness-slots), waits while the agent is busy or has none, and launches an agent in the existing checkout when none is alive. This holds whether or not the pull request is a merge candidate, and whatever `auto_merge` says. The message names the pull request, its branch, and the default branch and its tip SHA, and tells the agent to merge the default branch in, resolve the conflicts, run `verify_cmd`, and push without rebasing or force-pushing. Each hand-over counts toward `max_ci_repair_attempts` for that head SHA. The ledger counts hand-overs by their own effect keys, apart from CI repair attempts, so one does not use up the other.

The default branch tip is read, and heads compared with it, only when a candidate could merge or a pull request conflicts. GitLab discussions are read only for merge requests review triage passed, as part of listing open merge requests, so `egregore status` reads them too. It reads no tip and compares no heads. Each merge, branch update, refused merge or update, update notice, and conflict hand-over writes one daemon log line naming the project, the pull request, and the reason. The red-branch pause line says that dispatch, merges, and branch updates all wait.

## Comment hand-over

Each daemon pass gives every new comment on a pull request or issue to the agent working on it, so a maintainer steers an agent by commenting where the work lives.

- **Which comments:** conversation comments, review bodies, and inline review comments on GitHub, and every note in a GitLab discussion except system notes. The daemon reads comments on open pull requests whose head branch is checked out, and on GitHub and GitLab issues whose `egregore/issue-<n>` branch is checked out. A comment on anything else waits for no agent. Linear comments stay out of scope.
- **Who may steer:** only an author with write access. On GitHub that is a collaborator permission of `admin` or `write`. On GitLab it is the Developer role (access level 30) or higher. The daemon skips a comment from anyone else and logs the skip once.
- **The agent's own comments:** every agent ends each comment it posts on the forge with a hidden marker, `<!-- egregore:agent issue-<n> -->` for an issue's agent (`issue-<KEY>` on Linear) or `<!-- egregore:agent pr-<n> -->` on a branch that names no issue. The kickoff, CI repair, and comment prompts say so, and `egregore spec submit --blocked` appends it. The daemon skips a comment carrying the marker of the agent it would go to and logs the skip once. A comment carrying another agent's marker still reaches this one.
- **Routing:** a comment on a pull request goes to the agent on its head branch. A comment on an issue goes to the agent on the issue's branch, together with comments on that branch's pull request.
- **Hand-over:** comments for one branch travel together, oldest first. Each entry names the author, the kind of comment, its link, the file and line of an inline comment, and quotes the text. An idle or done agent in that checkout receives them with `hc send`. When no live agent sits there, the daemon launches one in the checkout with the comments in its prompt, on the same harness routing as CI repair. A busy agent receives them on a later pass, and a message for an idle agent waits for a [slot](#harness-slots) on its harness.
- **Once only:** the ledger records each comment it hands over or skips, so a comment reaches an agent once, across daemon restarts too. The comment cursor advances each pass but never past the oldest comment still waiting for a busy agent or a slot. A project's first pass only sets the cursor, so no agent receives a backlog of old comments.

## Stacked pull requests

A factory pull request can build on another that has not merged yet. Its base is the other pull request's head branch instead of the project's default branch. The pull request is stacked, and the one whose head is its base sits underneath it.

Each pass records in the ledger every open factory pull request whose base is the head branch of another open factory pull request, with that base. A pull request that targets a long-lived branch such as `develop` is not stacked, so its base never moves. The ledger keeps one row per base a pull request was stacked on, so a pull request moved one level down a stack still hears of the merge that moved it while its agent is busy. The ledger keeps it because GitHub moves a stacked pull request onto the default branch only when someone deletes the merged branch, and after that nothing on the pull request says it was ever stacked. The daemon does not rely on that deletion, so the result does not depend on forge settings.

For each recorded pull request that is still open, the daemon asks the forge for the pull request underneath:

- **It merged.** The daemon changes the stacked pull request's base to the merged pull request's own base, as GitHub does when it deletes a merged branch. A stack of three settles one level at a time. When the forge has already made the change, the daemon skips it. It then tells the implementing agent, with `hc send`, which pull request merged, its merge commit SHA, and the new base, that work held for it can go on, and that egregore will bring the new base into its branch or ask it to resolve conflicts.
- **It closed without merging.** The base stays, and the daemon tells the agent that the pull request underneath closed unmerged.
- **Someone restacked it by hand.** The stacked pull request targets a third branch. The daemon leaves it alone, and a later row tracks the new base when it is another factory pull request's head.

Each merge or close hands over once per stacked pull request, across daemon restarts too, because its effect key names the recorded base, the pull request underneath, and how it ended. A busy agent hears on a later pass, and so does an idle agent whose harness has no [slot](#harness-slots) to give, while the base still changes. With no live agent, the base still changes and the daemon sends nothing, so an agent started later never gets a stale message. Each base change and each message writes a daemon log line naming the project, both pull requests, and the reason. `egregore status` makes none of these forge calls.

A stacked pull request opened and settled between two passes is never recorded. Bringing the new base into the stacked branch is a separate step.

## Spec stage

A project opts in with `[spec] enabled = true` in its manifest. Without the table, or with `enabled = false`, dispatch launches implementing agents as before.

1. Dispatch claims a ready issue and launches a spec agent in the issue's worktree, labelled `egregore.stage=spec`. The spec agent reads the issue and the code, and writes no code.
2. The spec agent runs `egregore spec submit`. The spec goes into the issue description, so the maintainer reads it where the issue lives. On GitHub and GitLab it sits in a `<details><summary>Spec</summary>` block, and on Linear in a `+++ Spec` block. Submitting again rewrites that section and leaves the rest of the description as it was. Both forms start with a line that ends issue triage's `## Open` section, so the spec never reads as open questions.
3. Once the spec agent goes idle or done, the spec handover reconciler closes its terminal and launches an implementing agent in the same worktree, labelled `egregore.stage=implement`. Its kickoff prompt carries the issue title and the description as the tracker holds it, Spec section included. The handover's effect key names the claim episode, so each episode hands over once, across daemon restarts too.

When `[demiurge]` is configured, spec hand-over gates on a demiurge review before launching the implementing agent. See [Demiurge](#demiurge).

An agent that cannot write a spec runs `egregore spec submit --blocked` instead, which sends the issue back to the maintainer. A spec agent that stops without doing either is a stall. See [Stall watch](#stall-watch).

## Demiurge

The demiurge is one long-lived agent (`egregore-demiurge`) that sits between the maintainer and the servitors across all projects in the machine configuration. It runs in the directory `egregore run` or `egregore start` started in, with no worktree and no branch, and carries `egregore.role=demiurge` instead of `egregore.harness` so it takes no harness slot and does not hold the OS sleep block.

`egregore start [--config <path>]`, which a bare `egregore` runs, starts the factory so the maintainer can see the demiurge. It launches `egregore-demiurge` in the Herdr space of the terminal it started in, then starts `egregore run` as a terminal named `egregore` whose parent is the demiurge. The daemon appears as its own terminal and ends when the demiurge's program ends. A live demiurge or daemon is left alone. The command then attaches the terminal to the demiurge with `hc attach`, unless it already runs inside an `hc` terminal. Without `[demiurge]`, it warns on stderr that no orchestrator is configured and runs the daemon in the foreground instead.

### Duties in priority order

1. **Answer the maintainer.** Maintainer questions come before everything else and get answers, not changes.
2. **Decide what servitors report.** Servitors report with `hc send egregore-demiurge` when a demiurge is live. The demiurge verifies reports against the issue, maintainer decisions, and code before relaying them or raising a decision.
3. **Gate the work.** It reviews specs before hand-over with `egregore spec review`, confirms configured `review_passes` ran on open pull requests, and reads core diff changes before telling the maintainer a pull request is ready.
4. **Watch the factory.** Every `watch_minutes` (default `15`), it compares `daemon.log` since its last watch with `hc ls`, `egregore status`, and recent forge activity, searches open issues first, and files each real gap with `egregore file` (no `--triage`) or adds evidence to an existing issue. Repeated mechanical tasks become daemon issues. It unsticks servitors only for mechanical faults and never edits a servitor's worktree.
5. **Shape issues.** It drafts issues requested by the maintainer in the repository's template, files them with `egregore file`, and iterates `egregore:triage` feedback until ready or blocked on a decision.

### Configuration (`[demiurge]`) and model fallback

When `[demiurge]` is set in `~/.config/egregore/config.toml`, each daemon pass launches `egregore-demiurge` if none is live. When `[demiurge].harness` is omitted, the fallback chain defaults to `antigravity` (`gemini-pro-orchestrator-neon`), then `claude` (`fable`, `opus`). When `harness` is set explicitly, `claude` defaults to `["fable", "opus"]`, `antigravity` defaults to `["gemini-pro-orchestrator-neon"]`, and `pi` or any other harness must declare `[demiurge.models.<harness>]` or `egregore diagnose` fails.

Model entries may be a model string or `{ model = "...", mode = "..." }`. Only a real rate-limit or usage-allowance refusal cools a model down in `model_cooldowns` and falls back to the next candidate. A start timeout fails without cooling the model down.

```toml
[demiurge]
effort = "high"
review_passes = ["/simplify", "/code-review medium"]
thorough_priorities = ["p0"]
spec_review_minutes = 15
watch_minutes = 15
```

### Spec review gate and review passes

- **Spec review:** After `egregore spec submit`, `SpecHandover` sends one review request to `egregore-demiurge` and waits until `egregore spec review <issue> --approve` or `--revise <file>` runs. `--revise` replaces the issue's spec section before hand-over. When no demiurge is live, or none answers within `spec_review_minutes`, hand-over proceeds and logs why.
- **Review passes:** Implementing prompts carry `[demiurge].review_passes`. Any issue whose priority or label matches `thorough_priorities` swaps the `/code-review` level for `xhigh`.

### Notifications (`[notify]`) and conversational decisions

`[notify]` configures one or more `Notifier` adapters triggered by `egregore ask` (in addition to a one-line `hc send` notice to `egregore-demiurge` when live):

- `[notify.discord]`: sets `user_id` to DM the maintainer using `DISCORD_BOT_TOKEN` (from env or system keyring `service="egregore"`, `key="DISCORD_BOT_TOKEN"`). On each daemon pass, `egregore run` polls that DM channel read-only (`GET`) for replies matching a pending decision by reply reference, `#<id>` prefix, or sole pending decision, and routes them through `egregore answer`.
- `[notify.herdr]`: resolves `egregore-demiurge` via `hc get --json` and runs `herdr-app do agent.focus` (`action = "focus"`, default) or `herdr-app do terminal.peek` (`action = "peek"`).

Notification failures are logged without failing `egregore ask`. Conversational decisions made outside `egregore ask` are recorded as delivered answers with `egregore decisions record <issue> --question ... --answer ...`.

## Stall watch

The stall watch judges each agent that carries the daemon's stage labels by its stage and by what its session shows. `hc get` gives the terminal's state, its status message and the time that message was set, and its foreground command. The daemon keeps one activity mark per agent in the `agent_activity` table and moves it forward whenever the state, the status message, or the foreground command changes. An agent's quiet time runs from the later of its mark and its status time, so a daemon restart does not reset it.

An agent is stalled when it shows one of these for its harness's `stall_minutes`:

| Stage | Stall |
| --- | --- |
| Spec | Resting (`idle`, `done`, `error`, or no state) while its issue is claimed and no spec was submitted in the current claim episode. |
| Implement | Resting while its issue is claimed and its branch has no open pull request. |
| Repair | Resting while CI still fails on the head the daemon sent it, and no newer run of that workflow has started. |
| Any | Working (any other state) with the same status message and foreground command. |

An implementing agent that rests with an open pull request waits for CI or review and is never stalled. A repair agent rests the same way once CI passes or a newer run starts. The stall watch skips an agent the daemon launched or messaged earlier in the pass, and skips a pass whose issue, pull request, or checkout reads failed for the agent's project.

The first time it sees a stall, the daemon sends the agent one `hc send` message. The message names the agent's stage and issue or pull request, what the daemon saw, the step its stage expects (`egregore spec submit` or `--blocked`, opening a pull request, or pushing a CI fix), and when the daemon stops it. A resting agent gets the nudge only once it has a [slot](#harness-slots), and until then the nudge waits for a later pass and the stop timer does not start. A working agent already holds its slot. The ledger records the nudge against the agent and the stall, so each stall gets one nudge, including across daemon restarts. A working agent that moves to a new status and sticks there is a new stall. A resting agent that answers the nudge with a few words and rests again is the same stall.

When the agent is still stalled `stall_minutes` after its nudge, the daemon stops it:

1. It closes the agent's terminal with `hc kill` and `hc rm`. From then on the agent takes no harness slot and does not hold the sleep inhibitor.
2. For a spec or implementing agent, it releases the issue. It removes `egregore:in-progress` on GitHub and GitLab, or moves a Linear issue to `not_ready_state`, and comments on the issue. The comment names the stage, the stall, the last status message, the foreground command, how long before the stop the nudge went out, the last commit on the agent's branch, and its pull request or the absence of one. It ends with the stopped agent's marker, so [comment hand-over](#comment-hand-over) takes it for that agent's own comment and launches nothing. With no stage label left, the issue waits until the maintainer marks it ready again.
3. It writes the same facts to the daemon log. A CI repair agent has no claimed issue, so its stop goes to the daemon log only.

The stall watch samples each agent once per pass, so it misses changes that come and go between two passes, and it acts up to `poll_interval_secs` after a window ends. An agent whose harness reports no status message is judged on its state and foreground command alone.

## Already-solved issues

Issues wait in the queue, and another pull request, a refactor, or the maintainer can solve one before an agent picks it up. The implementing agent's kickoff prompt tells it to check first, before it changes anything.

1. The agent fetches `origin/<default_branch>` and looks for the commit, pull request, file, or test that meets each acceptance criterion. A criterion that holds only in part is not met, and the agent implements the issue as usual.
2. When every criterion already holds, the agent writes no code and opens no pull request. It writes a comment that lists each acceptance criterion with the commit, pull request, file, or test that meets it, and runs `egregore resolve`.
3. `egregore resolve` comments, labels the issue `egregore:duplicate`, and closes it on the tracker, then records the resolution in the ledger.
4. On the next pass, claim release removes `egregore:in-progress` and keeps `egregore:duplicate`. Worktree cleanup removes the worktree and its branch and closes the agent's terminal. The closed issue leaves the open-issue listing, so `egregore status` no longer shows it.

Egregore does not check the comment's evidence. A maintainer who disagrees reopens the issue and relabels it by hand.

## Self-repair and self-improvement loops

Coding agents record snags with `egregore report`. Each snag carries a `fingerprint`, `kind` (`repair` or `improvement`), `repo`, `model`, `summary`, and optional `hypothesis`. The fingerprint is a hash of the kind, the repository, and the whitespace-normalized summary, so repeat reports increment one record.

The first report of a fingerprint files an issue on the project's snag target, unless the target is `ledger` or the report passes `--no-issue`. A `repair` snag becomes a `[self-repair]` `Bug` at `p1`, and an `improvement` snag becomes a `[self-improvement]` `Enhancement` at `p2`. Both carry a `snag:<kind>` label and go straight to triage. Because `egregore` manages itself as a project, issue triage judges the generated issue, and `Review triage` judges any self-modification PR before merge.

The `/mend` command reviews the recorded snags in an interactive session and proposes fixes for the maintainer to approve.

## SQLite ledger and factory tuning

Egregore stores operational history in `~/.local/share/egregore/egregore.db` using SQLite WAL mode. Its tables include:

- `runs`: dispatched sessions, harness, model, effort, repo, issue number, start and end timestamps, terminal outcome.
- `triage_verdicts`: issue and review triage results, the names of held classifiers, `merges_on`/`starts_on` probabilities, and fixed-rule hold reasons. Lints hold nothing, so they never appear among the held classifiers.
- `overrides`: head SHAs where `Review triage` posted `action_required` and the maintainer subsequently approved the same SHA or added `egregore:bypass` without pushing new commits.
- `ci_failures`: failing PR head SHAs, workflow names, timestamps, and repair attempt counts.
- `harness_state`: active slots, recent rate-limit hits, and cooldown expiration timestamps.
- `snags`: fingerprinted repair and improvement events and linked issue numbers.
- `agent_activity`: each live agent's last state, status message, and foreground command, and when it last changed. See [Stall watch](#stall-watch).
- `daemon_actions`: effect keys the daemon applied, such as issue claims, spec handovers, and each comment handed over or skipped, so no effect runs twice across restarts.
- `branch_updates`: branch updates the daemon asked the forge for, one row per repository, pull request, and head it updated from, with the tip it brought in, so the agent hears once the new head shows and the queue knows which update is still landing.
- `held_messages`: messages for idle agents that waited for a harness slot in the latest pass, per repository, each with its terminal, what it is about, why it waits, and when it was first held.
- `stacked_pull_requests`: open factory pull requests stacked on another pull request's branch, one row per repository, pull request, and base it was recorded on.
- `spec_submissions`: specs submitted with `egregore spec submit`, one row per repository, issue, and claim episode, with the default-branch commit the spec was written against.
- `resolutions`: issues closed with `egregore resolve`, one row per repository, issue, and claim episode, with the worktree branch the agent ran on. The daemon reads the stored issue with the project's configured tracker.
- `decisions`: agent questions asked with `egregore ask` (and conversational answers recorded with `egregore decisions record`), with the project, tracker kind, issue, asking terminal, question, options, recommendation, context, timestamps, answer, and delivery status.
- `model_cooldowns`: per-`(harness, model)` cooldown deadlines and error reasons for demiurge model fallback.
- `spec_reviews`: demiurge spec review verdicts (`approved` or `revised`) per repository, issue, and claim episode.
- `decision_notifications`: external channel and message IDs for decision notifications sent by `[notify]` adapters.
- `notification_cursors`: latest external message ID processed per notification channel during read-only reply polling.
- `digests`: timestamp and cursor of sent morning digests.

`egregore tally` computes per-classifier override rates (`overridden_holds / total_holds`) and first-pass merge rates by `(repo, harness, model, issue_type)` so noisy classifiers and weak routing tiers are visible in data.

## Morning email digest

`egregore brief` prints the digest, and `egregore brief --send` emails it through the Resend API. The daemon also sends it once a day, from the first pass that runs during the hour `[digest].hour` in `America/Regina`. It skips the send when `[digest].enabled` is false or when no API key or recipient is set. Each digest covers activity since the previous entry in `digests`. The API key comes from `RESEND_API_KEY` or the system keyring (service `egregore`, account `RESEND_API_KEY`). The recipient comes from `--to`, `[digest].to`, or `EGREGORE_DIGEST_TO`. Secrets never live in the repository.

The digest has three sections:

1. **Activity:** runs started, issue triages, review triages, and CI repair attempts.
2. **Factory tuning:** review classifiers by override rate (overrides over holds) per repository.
3. **Recent snags:** each snag's kind, count, repository, model, linked issue, and summary.

## Phased implementation roadmap

1. **Phase 1: Core extraction and GitHub migration.**
   Rust CLI structure, label reconciliation, pattern matching, issue and review fixed rules, Jev HTTP client, GitHub REST and GraphQL client, `triage issue`, `triage review`, `sync`, `diagnose`, `tally`, SQLite ledger schema, centralized reusable workflows, skills moved into `skills/`, CI, rustdoc, and mutation assurance suite with local HTTP walking-skeleton tests, and `chorus-rust` migrated off Linear.
2. **Phase 2: Local daemon, universal hooks, and usage optimization.**
   `egregore run`, multi-project worktree management with shared `CARGO_TARGET_DIR`, Herdr (`hc`) orchestration, `egregore hook` (`start`, `guard`, `preflight`, `commit-msg`, `stop`), harness quota and cooldown tracking, schedule windows, tiered routing, the red-branch pause, `file`, and `open`.
3. **Phase 3: Closed loops, mending, and digest.**
   Debounced CI repair, the daemon's merge queue and conflict hand-over, `egregore report` and `/mend`, override detection and `egregore tally`, and the scheduled morning digest.
