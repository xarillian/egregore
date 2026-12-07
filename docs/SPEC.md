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

- **Single agentic monorepo:** `~/dev/projects/egregore` is the primary repository for shared agentic tooling, skills, and factory workflows. Machine dotfiles (`~/.agents`) hold only host-specific harness wiring, personal profiles, and symlinks consuming `egregore`.
- **Workspace architecture:** `egregore` is structured as a 5-crate Rust workspace enforcing clean dependency boundaries at compile time:
  - `crates/domain`: pure domain types, `.agents/egregore.toml` config, guardrail matching, fixed triage rules, classifier scoring, Markdown summary rendering, and port traits.
  - `crates/engine`: orchestration workflows (`triage`, `sync`, `doctor`) depending only on `egregore-domain`.
  - `crates/adapters`: concrete implementations for GitHub and GitLab (`CodeForge` and `IssueTracker`), Linear (`IssueTracker`), Jev (`ClassifierBackend`), CLI harness voting (`ClassifierBackend`), local decision models through `chorus-decide` (`ClassifierBackend`), local git/rule execution, and SQLite telemetry.
  - `crates/cli`: the `egregore` CLI binary wiring concrete adapters from project configuration.
  - `crates/integration`: walking-skeleton integration tests against local HTTP servers, temp git repos, and SQLite.
- **Public repository:** `xarillian/egregore` is public so target repositories can call centralized GitHub Reusable Workflows (`issue-triage.yml`, `review-triage.yml`, `approval.yml`) via `workflow_call`.
- **Caller stubs:** Participating repositories carry minimal `.github/workflows/egregore-*.yml` caller stubs pinned to an `egregore` release tag or commit SHA. `egregore sync` creates and updates those stubs.

## Shared skills

`egregore/skills/` is the canonical home for cross-project delivery and writing skills:

- `humanize`
- `humanize-technical`
- `pr-authoring`
- `implementation-flow`
- `branch-standards`
- `commit-standards`
- `mending` (updated to invoke `egregore report`)

`~/.agents/skills` links to `egregore/skills/` so interactive sessions and factory-dispatched sessions read the same skill definitions.

## Forge and tracker contract

Egregore reads forge and tracker state directly: GitHub or GitLab for code, and GitHub, GitLab, or Linear for issues.

### Standardized labels

`egregore sync` creates and reconciles the following labels on every managed repository.

| Label | Scope | Meaning |
|---|---|---|
| `egregore:triage` | Issue | Maintainer offers the issue for readiness triage |
| `egregore:under-specified` | Issue | Issue failed readiness triage and holds feedback comments |
| `egregore:implementation` | Issue | Issue passed readiness triage and awaits pickup |
| `egregore:in-progress` | Issue | Issue is claimed by an active worktree and agent |
| `egregore:needs-human` | Issue | Agent stopped on an open decision, guardrail block, or retry cap |
| `egregore:review` | Pull request | Maintainer requests review triage on an external PR or current head commit |
| `egregore:bypass` | Pull request | Maintainer signs off the current head commit to bypass review triage |
| `p0`, `p1`, `p2`, `p3` | Issue | Priority from urgent (`p0`) to low (`p3`). Unlabelled issues sort last |

### Native GitHub metadata

- **Issue types:** Code triage skips non-code GitHub Issue Types (`Decision`, `Research`).
- **Dependencies:** Pickup queries GitHub GraphQL `blockedBy` nodes and skips any issue with an open blocker.
- **Collapsible blocks:** `## Open` section parsing ends at the next Markdown heading, a line starting with `<details` (case-insensitive), or `+++`.
- **PR-to-issue linking:** Review triage extracts the linked issue from `Closes #N`, `Fixes #N`, or `Resolves #N` in the PR body, falling back to the branch name (`egregore/<n>-<slug>` or `feature/<n>-<slug>`).

## Per-project manifest

Each managed repository provides `.agents/egregore.toml` alongside `.agents/guardrails`, `.agents/protected`, and `.agents/classifiers/{issues,review}/*.yml`, and optionally `.agents/lints/*.yml`.

```toml
default_branch = "master"
verify_cmd = ["cargo", "xtask"]

# Optional deterministic diff rules run from the trusted default branch during review triage.
# Expected stdout: one JSON object per line, {"reason": "...", "findings": ["..."]}.
review_rules_cmd = ["cargo", "xtask", "review-rules"]

# Optional fast check the `guard` hook runs before each agent edit.
guard_cmd = ["cargo", "xtask", "guard"]

[tracker]
kind = "github" # "github" | "linear"
# When kind = "linear":
# team_key = "ENG"
# triage_state = "Queued"       # offered for issue triage
# ready_state = "Agent Queue"   # passed triage; the daemon picks issues up from here
# claimed_state = "In Progress" # an agent is working on it
# not_ready_state = "Todo"      # failed triage, with a comment saying why
# The four states must all differ.

[classifier]
# Naming a backend here beats the machine's [decision].default; leaving it out lets the machine choose.
backend = "jev" # "jev" | "harness" | "local" | "none"
model = "jev-1.14.0"
# When backend = "harness":
# command = ["claude", "-p", "--output-format", "json"]
# samples = 3

[review]
max_diff_lines = 500
min_probability = 0.8
auto_merge = "squash" # "off" | "merge" | "squash" | "rebase"

[lint]
# Optional. Validated like [review].min_probability; defaults to 0.8 whatever [review] says.
min_probability = 0.8
# Optional. Model that judges the lints when the project's own cannot be built or fails a call.
fallback = "none" # "none" (the default) | "local" (the machine's [decision].default)

[worktree]
shared_target_dir = true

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

The name `jev` is reserved for Jev, so no local model may take it. A triage run picks its classifier in this order:

1. `--decision-model <name>` on `egregore triage issue` or `egregore triage review`.
2. The manifest's `[classifier]`, when it names a `backend`.
3. The machine's `[decision].default`.
4. The manifest's `[classifier]` defaults, which mean Jev.

A name that is neither `jev` nor a configured model is a configuration error that lists the known names. CI has no machine config, so it always runs the manifest's classifier.

A project whose code must never reach Jev sets `backend = "local"`. Triage then runs `--decision-model <name>` when it names a model under `[decision.models]`, and otherwise the machine's `[decision].default`. A missing `[decision]` table, a missing default, a default of `jev`, `--decision-model jev`, or an unknown name is a configuration error; triage never falls back to Jev. CI has no machine config, so triage of a local project fails there. A local project needs no `TYPESAFE_API_KEY`, and `egregore diagnose` fails its `local-backend` check unless the machine's default names a local model.

For each request Egregore runs `<command...> <path>`, writes the request as one JSON line to stdin, and closes stdin. `chorus-decide` loads the model, answers with one line, either `{"answers": {...}, "usage": {...}}` or `{"error": {"code": "...", "message": "..."}}`, and exits 0. A model that fails to load exits non-zero with the reason on stderr. An error line, a non-zero exit, output that is not a decision line, or a run longer than 300 seconds fails triage with a message naming the model. Triage feedback names the local model, and the review check reports it as `chorus:<name>`.

## Decision-model lints

A lint is a rubric the decision model judges against the diff an agent's change makes. Lints are advisory locally and blocking in CI: agents run them and climb against them while they work, pull request creation shows their result without refusing the pull request, and CI fails on a failing lint.

- **Where they live:** `.agents/lints/*.yml`, one lint per file, named by its file stem. A lint has the shape of a review classifier (`instructions`, `criteria`, `merges_on`), and the review classifier loader validates it. A repository without the directory has no lints; a directory with no `.yml` files is a configuration error.
- **Verdict:** a lint passes when the probabilities of its `merges_on` choices sum to at least `[lint].min_probability` (default `0.8`), as review triage decides a classifier.
- **What the model sees:** only `{"diff": ...}`, the unified diff from the merge base of the base ref and `HEAD` to the working tree's tracked files. Staged and unstaged edits count locally; CI judges `HEAD`. Untracked files do not count.
- **How lints differ from review classifiers:** lints judge the diff alone, so they need no issue, pull request, or forge access, and they run before a pull request exists. Review classifiers judge a pull request against its linked issue at the end.
- **Model choice:** lints pick their decision model as triage does (`--decision-model`, then the manifest's `[classifier]`, then the machine's `[decision].default`), so a `backend = "local"` project never reaches Jev. A project whose backend is `none` cannot run lints. The model is only connected when there are lints and a non-empty diff, so a run with nothing to judge needs no credentials.
- **Fallback:** `[lint] fallback` decides what judges when the project's model cannot be built (a missing `TYPESAFE_API_KEY`, say) or a call to it fails (a network or server error). With `"none"`, the default, the lints cannot run. With `"local"`, the machine's `[decision].default` judges instead when it names a local model, and the tally names that model and the project model's error. A model that answers is final, so a failing lint never falls back. Nothing falls back when `--decision-model` names a model, when the manifest names no backend (the machine's default already judges), or when the backend is `local`, so a local project never reaches Jev. CI has no machine config, so it never falls back. Fallback applies to lints only, not to triage.
- **Guardrails:** once `.agents/lints/` exists, `egregore diagnose` fails `guardrail-coverage` unless `.agents/guardrails` covers it, so an agent cannot weaken the lint it is climbing against. The `lints` check in `egregore diagnose` validates every lint, passes a repository without lints, and fails lints in a project whose backend is `none`.

`egregore lint [--base <ref>] [--repo-path <path>] [--decision-model <name>] [--config <path>]` prints one line per lint, such as `[PASS] comments  clean; passing choices 0.93` or `[FAIL] comments  restates; passing choices 0.12, needs 0.80`, giving the model's top choice and the probability mass on the lint's passing (`merges_on`) choices, then a tally naming the model. `--base` defaults to the manifest's `default_branch`. A repository without lints or with an empty diff passes with a line saying so. Exit codes:

| Code | Meaning |
|---|---|
| `0` | Every lint passed, or there was nothing to judge |
| `1` | At least one lint failed |
| `2` | The lints could not run: an invalid lint or manifest, a git error, no decision model, or a model failure with no fallback to judge instead |

The `preflight` hook and `egregore open` run the same lints against `origin/<base branch>`, the base CI lints against, after the PR body checks pass. Locally the lints are advisory: they never refuse the pull request, whether a lint fails or the lints cannot run. Preflight allows it and prints a notice marked advisory, carrying each lint's line and the tally when the model judged, or the reason when the lints could not run, with the pointer that CI blocks on a failing lint. Only the PR body checks refuse. CI runs `egregore lint --base origin/<base>` on pull requests and blocks on exit `1` or `2`.

## CLI and daemon subcommands

1. **`egregore triage issue <owner/repo> <number> [--decision-model <name>] [--config <path>]`**
   Runs on `egregore:triage` label events in GitHub Actions. Evaluates fixed rules (presence of `egregore:triage`, non-code `issueType` exclusion, empty `## Open` section), then scores `.agents/classifiers/issues/*.yml` with the chosen decision model, Jev by default (excluding bot and app comments so prior verdicts do not bias scoring). On pass, replaces `egregore:triage` (and `egregore:under-specified` if set) with `egregore:implementation`. On fail, replaces `egregore:triage` with `egregore:under-specified` and updates a single feedback comment listing failed checks and the model's top concern.

2. **`egregore triage review <owner/repo> --pr <number> [--dry-run] [--decision-model <name>] [--config <path>]`**
   Checks out the target repository's default branch so a PR cannot alter the rules, classifiers, or guardrails judging it. Fast-paths to `success` when the maintainer approved the exact head SHA or applied `egregore:bypass` after the head commit's CI run was created. Otherwise enforces fixed rules (external PR requires post-push `egregore:review`, CI succeeded on head, changed lines within `max_diff_lines`, no `.agents/guardrails` or `.agents/protected` edits, linked tracker issue present, and optional `review_rules_cmd` passes), runs the chosen decision model, Jev by default, against `.agents/classifiers/review/*.yml`, posts the `Review triage` check run with an action-first summary, and enables auto-merge when `success` and `auto_merge != "off"`.

   `--dry-run` decides the same verdict and prints it in the lint format instead of publishing it: no check run, comment, label, auto-merge change, or ledger row. It still fetches the pull request's refs into the checkout. It exits `0` when the change may merge on its own, `1` when triage holds it, and `2` when triage cannot run.

   Without `--pr` or `--head-sha`, the dry run reviews the working tree as if a pull request carried its change: everything since the merge base of `--base` (the manifest's `default_branch` by default) and `HEAD`, uncommitted edits to tracked files included, read by the same function `egregore lint` uses. It runs the fixed rules that need no pull request (`max_diff_lines`, guardrail and protected paths, `review_rules_cmd`, a named issue) and the review classifiers. The issue comes from `--issue`, or from the branch name or `--description <file>`, which stands in for the PR body. The dry run connects to the tracker only when a classifier reads that issue, so a change that names none is held without tracker credentials. Maintainer sign-off, CI, and the external-contributor label need a pull request, so the dry run skips them and says so, and the classifiers see an empty PR title. It chooses the decision model the way published triage does, so a `local` project never reaches Jev.

3. **`egregore run [--once]`**
   Local multi-project daemon configured by the machine configuration (`~/.config/egregore/config.toml`). Each pass executes six steps in order:
   1. Sync recent pull request, check, and review outcomes into SQLite, recording maintainer overrides.
   2. Remove finished worktrees, local branches, and factory Herdr terminals for merged or closed PRs unless dirty or occupied by a non-factory terminal.
   3. Check open factory PRs for debounced CI failures and resume repairs.
   4. Check active agent terminals for stalls or loop caps and escalate to `egregore:needs-human`.
   5. Check default-branch CI health per project, select eligible unblocked `egregore:implementation` issues across projects, route to an available `(harness, model, effort)`, swap to `egregore:in-progress`, prepare the worktree, and launch via `hc`.
   6. Aggregate new snags into self-repair or self-improvement issues and send the morning digest if due.

4. **`egregore hook <claude|antigravity|pi> <start|guard|preflight|commit-msg|stop>`**
   Uniform hook handler for supported agent harnesses. Enforces `.agents/guardrails`, wires `.githooks`, runs optional `guard_cmd`, validates Conventional Commits, validates PR descriptions against `pr-authoring`, `humanize`, and `humanize-technical` rules and shows the advisory lint results before PR submission, and runs `verify_cmd` on unchanged-cache miss at `stop`.

5. **`egregore file` and `egregore open`**
   Structured issue creation (using repository templates, issue types, priority labels, and `blockedBy` links, without adding `egregore:triage` when invoked by coding agents) and structured PR creation that runs the `preflight` formatting and `humanize` checks and the advisory lints locally before calling the forge.

6. **`egregore report` and `egregore mend`**
   Captures tool failures, stale documentation, host quirks, and workflow friction into SQLite and drives the self-repair and self-improvement loops. `report` files a new snag where the `[snags]` table of the reporting checkout points (`--project`, the current directory by default). A checkout without `.agents/egregore.toml` keeps its snags in the local ledger, so a private repository's friction never reaches a public tracker by default.

7. **`egregore lint [--base <ref>] [--repo-path <path>] [--decision-model <name>] [--config <path>]`**
   Judges the working tree's diff against `.agents/lints/*.yml`. See [Decision-model lints](#decision-model-lints).

8. **`egregore init`, `egregore sync`, `egregore diagnose`, `egregore brief`, and `egregore tally`**
   Bootstraps repositories, reconciles labels and reusable workflow stubs, verifies local and GitHub readiness (`gh`, `TYPESAFE_API_KEY`, `hc`, guardrail coverage, branch protection, and each local decision model's file and command), sends email digests, and prints tuning metrics.

## Usage optimization

- **Quota and rate-limit circuit breakers:** Track active slots, rate-limit errors, and cooldown deadlines per harness in SQLite. When one harness hits a cap, dispatch shifts eligible work to remaining harnesses instead of retrying the blocked harness.
- **Schedule windows:** Time-of-day profiles in `~/.config/egregore/config.toml` control slot concurrency (for example, holding headroom during daytime interactive work and draining queued work overnight).
- **Complexity-tiered routing:** Routing rules map `(repo, issue_type, labels)` to `(harness, model, effort)` so `Docs` and small `Enhancement` issues use lighter tiers while `Feature` and `Bug` work receive frontier capacity.
- **Dispatch gating:** Event-driven issue triage rejects under-specified issues before local dispatch. The red-branch pause stops dispatch to a repository while its default branch CI is failing.
- **Shared build cache:** When `[worktree].shared_target_dir` is enabled, `egregore` sets `CARGO_TARGET_DIR` to a per-repository shared directory so new worktrees reuse compiled artifacts.
- **Watchdog:** Bounds agent wall time and repeated stop-hook failures, cleanly terminates runaway terminals, posts the failure state on the issue, and swaps `egregore:in-progress` to `egregore:needs-human`.

## Closed-loop CI repair

Egregore repairs failing factory PRs without interrupting active runs or fighting in-flight CI:

1. Inspect check runs and workflow runs on the PR's current `head_sha`, excluding `Review triage` and `Approval`.
2. Require zero non-triage checks in `queued` or `in_progress` state.
3. Require at least one failing check whose latest `completed_at` timestamp is older than `ci_repair_debounce_minutes` (default `10`), with no newer run started since.
4. Require zero active agent terminals inside that PR's worktree and `repair_attempts < max_repair_attempts` (default `2`).
5. Fetch failing job log tails, resume the agent in its existing worktree with the failure context, and increment `repair_attempts` in SQLite. Once attempts are exhausted, post a summary comment on the issue and PR and apply `egregore:needs-human`.

## Self-repair and self-improvement loops

Snags come from two sources: coding agents running `egregore report` and automatic daemon capture on hook, API, worktree, or Herdr failures. Each snag carries a normalized `fingerprint`, `kind` (`repair` or `improvement`), `repo`, `model`, `summary`, and `hypothesis`.

- **Self-repair:** When a repair fingerprint reaches its severity or count threshold, Egregore searches open issues on the project's snag target for that fingerprint. If none exists, it creates a complete issue matching the `egregore` issue template (Description, numbered Acceptance Criteria, Out of Scope, Notes for Agents) and applies `egregore:triage` immediately. Because `egregore` manages itself as a project, `triage issue` validates the generated issue via Jev and `Review triage` gates any self-modification PR before merge.
- **Self-improvement:** Analyzes SQLite records for repeated workarounds, slow steps, harness failure skew, and high classifier override rates. Surfaces proposals in the morning digest and opens deduplicated `Enhancement` issues on `xarillian/egregore` or the affected repository.

## SQLite ledger and factory tuning

Egregore stores operational history in `~/.local/share/egregore/egregore.db` using SQLite WAL mode across seven tables:

- `runs`: dispatched sessions, harness, model, effort, repo, issue number, start and end timestamps, terminal outcome.
- `triage_verdicts`: issue and review triage results, classifier names, `merges_on`/`starts_on` probabilities, and fixed-rule hold reasons.
- `overrides`: head SHAs where `Review triage` posted `action_required` and the maintainer subsequently approved the same SHA or added `egregore:bypass` without pushing new commits.
- `ci_failures`: failing PR head SHAs, workflow names, timestamps, and repair attempt counts.
- `harness_state`: active slots, recent rate-limit hits, and cooldown expiration timestamps.
- `snags`: fingerprinted repair and improvement events and linked issue numbers.
- `digests`: timestamp and cursor of sent morning digests.

`egregore tally` computes per-classifier override rates (`overridden_holds / total_holds`) and first-pass merge rates by `(repo, harness, model, issue_type)` so noisy classifiers and weak routing tiers are visible in data.

## Morning email digest

`egregore brief --send` emails a daily summary at the configured local time (`America/Regina`), covering all activity since the previous entry in `digests`. Mail transport uses SMTP with recipient address and credentials supplied through environment variables, GitHub Actions secrets, or `secret-tool` (never committed to the repository).

Sections appear in action-first order:

1. **Needs attention:** PRs held by `Review triage` with hold reasons and links, `egregore:needs-human` issues with the agent's question, and issues bounced to `egregore:under-specified`.
2. **Shipped:** Merged and auto-merged PRs plus successful CI self-repairs.
3. **Queue and harness health:** Active worktrees, queued depth per repository, and active rate-limit cooldowns.
4. **Factory tuning and mending:** New or updated `xarillian/egregore` self-repair issues, recurring snags, and the highest-override review classifiers.

## Phased implementation roadmap

1. **Phase 1: Core extraction and GitHub migration.**
   Rust CLI structure, label reconciliation, pattern matching, issue and review fixed rules, Jev HTTP client, GitHub REST and GraphQL client, `triage issue`, `triage review`, `init`, `sync`, `diagnose`, `tally`, SQLite ledger schema, centralized reusable workflows, skills moved to `egregore/skills/`, CI/rustdoc/mutation assurance suite with local HTTP walking-skeleton tests, and `chorus-rust` migrated off Linear.
2. **Phase 2: Local daemon, universal hooks, and usage optimization.**
   `egregore run`, multi-project worktree management with shared `CARGO_TARGET_DIR`, Herdr (`hc`) orchestration, `egregore hook` (`guard`, `preflight` humanize validation, `commit-msg`, `stop`), harness quota and cooldown tracking, schedule windows, tiered routing, the red-branch pause, `file`, and `open`.
3. **Phase 3: Closed loops, mending, and digest.**
   Debounced CI repair, auto-merge enablement, `egregore report` and `egregore mend` self-repair/self-improvement issue loops, override detection and `egregore tally`, and the scheduled SMTP morning digest.
