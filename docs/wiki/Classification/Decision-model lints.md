---
summary: Rubrics a decision model judges against a change's diff, posted on a pull request as the `Lints` status that agents repair.
tags: [egregore/classification]
---
# Decision-model lints

A lint is a rubric the decision model judges against the diff a change makes. Lints run before a pull request opens, where they only advise, and in CI, where a failed lint fails the `Lints` commit status and the daemon has an agent repair it. [[triage review]] does not judge lints.

## Lint files

Each lint is one file in `.agents/lints/*.yml`, named by its file stem. A lint has the shape of a review classifier (`instructions`, `criteria`, `merges_on`), and the review classifier loader validates it. Three more keys are optional:

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | A disabled lint is not judged. |
| `files` | every file | Path patterns, in `.agents/guardrails` syntax, of the files the lint judges. |
| `thresholds` | `[lint] thresholds` | Replaces the project's thresholds for this lint. |

A repository without the directory, or with every lint disabled, has no lints. A directory with no `.yml` files is a configuration error.

## Thresholds and results

A lint's confidence is the summed probability of its `merges_on` choices. `thresholds` lists `at_least` values from the highest down to `0`, and the first one the confidence reaches gives the result. The default passes at `0.8` and fails below it.

| Result | Before a pull request | `Lints` status | Merge |
|---|---|---|---|
| `pass` | `[PASS]` | success | allowed |
| `warn` | `[WARN]` | success, naming the lint | allowed |
| `hold` | `[HOLD]` | pending, naming the lint | waits for the maintainer |
| `fail` | `[FAIL]` | failure, naming the lint | waits for a repair or the maintainer |

## Settings

`[lint]` in `.agents/egregore.toml` takes these keys. [[Project manifest]] lists their types.

| Key | Meaning |
|---|---|
| `thresholds` | Thresholds of every lint whose file sets none. |
| `exclude` | Path patterns that no lint judges. |
| `run` | `before` a pull request, in `ci`, or `both` (default). |
| `backend`, `model`, `command`, `samples` | The lints' own judge. Without `backend`, `[classifier]` judges them. |
| `fallback` | `local` lets the machine's local model judge when the lints' judge cannot, before a pull request only. |

`egregore config migrate` rewrites the earlier `[lint] min_probability` key as `thresholds`.

## What the model sees

The model sees only `{"diff": ...}`, without [[Generated files|generated files]] and without the paths `exclude` names. A lint with `files` sees only those files. Lints that see the same diff share one request, and a lint left with no file is not asked. A file whose path the diff does not give, such as a binary file or a pure rename, stays in the diff.

Lints need no issue, pull request, or forge access. A project whose judge is `none` cannot run them, and a `backend = "local"` project never reaches Jev.

## Before a pull request

`egregore lint [--base <ref>] [--repo-path <path>] [--decision-model <name>] [--config <path>]` judges everything from the merge base of `--base` (the manifest's `default_branch` by default) and `HEAD` to the working tree's tracked files. Untracked files do not count. It prints one line per lint, such as `[FAIL] comments  restates; passing choices 0.12, needs 0.80`, then a tally naming the model. It runs whatever `run` says.

| Code | Meaning |
|---|---|
| `0` | No lint failed, or there was nothing to judge |
| `1` | At least one lint failed |
| `2` | The lints could not run: an invalid lint or manifest, a git error, no decision model, or a model failure with no fallback |

When `run` is `before` or `both`, the `preflight` hook and `egregore pr open` run the lints against `origin/<base branch>` after the PR body checks pass. A failed lint, or lints that cannot run, never refuses the pull request.

**Fallback:** with `[lint] fallback = "local"`, the machine's `[decision].default` judges when the lints' judge cannot be built (a missing `TYPESAFE_API_KEY`, say) or a call to it fails, and the tally names that model and the error. A model that answers is final. Nothing falls back when `--decision-model` names a model, when the manifest names no backend, or when the backend is `local`.

## In CI

The `Lints` job of the reusable `review-triage.yml` workflow runs `egregore triage lints <owner/repo>`, which takes the event arguments of [[triage review]]. It reads the manifest and the lints from a checkout of the default branch, so a pull request cannot weaken what judges it.

The command checks these in order:

1. No enabled lint, or `run = "before"`: it publishes nothing.
2. The commit is no longer the head of an open pull request: nothing.
3. The maintainer approved the head: success, without asking the model.
4. A fork pull request lacks a current `egregore:review` label: nothing.
5. CI has not passed: nothing.
6. No changed file is left for any lint: success.
7. It judges the lints, writes the report, and posts the status.

| Status | Description | Daemon |
|---|---|---|
| success | `Lints pass`, `No lint applies to this change`, or `Approved by the maintainer` | May merge |
| success | `Lints pass with warnings: <names>` | May merge |
| failure | `Lints failed: <names>` | Repairs |
| pending | `Held for the operator: <names>` | Tells the operator on the board |
| failure | `The decision model could not answer: <cause>` | Waits for the next push |
| pending | `Too large for the decision model: <size>` | Waits for approval |

The command exits `0` after any verdict, a failed lint included. It exits non-zero when the lints cannot load or the model cannot answer. Neither Egregore nor the agent runs the job again for the same head.

**Report:** one comment on the pull request, edited in place on each head. It lists each lint that did not pass with its result, answer, confidence, threshold, and instructions. A pull request whose lints all pass from the start gets no comment.

On GitHub the daemon trusts a `Lints` status and report only from `github-actions[bot]`, and on Forgejo only from the maintainer. On GitLab a project adds the job to its own `.gitlab-ci.yml` with `allow_failure: true`, and the report's author needs write access. The job goes in a stage after the tests, because it does not wait for CI there: it is part of the pipeline it would wait for. A status that did not pass keeps that pipeline from passing, so an approval merges only after a new run posts success.

A project whose workflow stubs name an Egregore ref without the `Lints` job gets no status, and its merges wait. Move the stubs with `egregore sync --egregore-ref`.

A project whose [[triage review#Where it runs|review triage runs in the daemon]] and that has no review workflow gets no `Lints` status, and its merges need none. The same holds on Forgejo even with the workflow, because the daemon starts it there only for review triage in CI. The agent's own run before it finishes still checks the lints. With `[lint] run = "ci"`, nothing would run them, and the `lints` check of `egregore diagnose` fails.

## The daemon

- **Repair:** a failed status goes to [[CI repair]] after `[ci] repair_delay_minutes`, unless the head awaits reapproval after a branch update. Lint repairs and CI repairs share `[ci] max_repair_attempts`. The agent's message carries the report, or the status description and a pointer to `egregore lint` when no usable report exists.
- **Merge:** when the project has a lint that runs in CI, and a workflow that runs it, the [[Merge queue|merge queue]] waits for a passing `Lints` status. A posted status that did not pass blocks the merge in any project. The daemon checks this itself, not as a forge required check.
- **Holds:** a pull request that the lints hold gets one board thread that quotes the report. While the thread is open, each later held head adds a reply with its own report. The reply brings back a thread that the operator dismissed. The hold stays while CI repeats on the held head, so a rerun does not end a reminder on the thread. See [[divining]].
- **Approval:** a maintainer approval of the head on the forge clears a failed, held, unanswered, or oversized result.

## Guardrails

Once `.agents/lints/` exists, `egregore diagnose` fails `guardrail-coverage` unless `.agents/guardrails` covers it. Its `lints` check validates every lint and fails when the lints' judge is `none`, or is a local model while `run` includes CI.

## See also

- [[Jev]]
- [[Generated files]]
- [[Local decision models]]
- [[triage review]]
- [[CI repair]]
- [[Merge queue]]
- [[hook]]
- [[file and open]]
