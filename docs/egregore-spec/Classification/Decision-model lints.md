---
summary: Rubrics a decision model judges against an agent's diff; they advise and never hold a pull request.
tags: [egregore/classification]
---
# Decision-model lints

A lint is a rubric the decision model judges against the diff an agent's change makes. Lints are feedback for the implementing agent and never hold a pull request: agents may run them for early advice while they work, pull request creation shows their result without refusing the pull request, and review triage names a failing lint on its verdict for the agent to fix. A passing `verify_cmd` is the only local requirement for opening a pull request, so lints that cannot run locally never stop one.

- **Where they live:** `.agents/lints/*.yml`, one lint per file, named by its file stem. A lint has the shape of a review classifier (`instructions`, `criteria`, `merges_on`), and the review classifier loader validates it. A repository without the directory has no lints, while a directory with no `.yml` files is a configuration error.
- **Verdict:** a lint passes when the probabilities of its `merges_on` choices sum to at least `[lint].min_probability` (default `0.8`), as review triage decides a classifier.
- **What the model sees:** only `{"diff": ...}`, the unified diff from the merge base of the base ref and `HEAD` to the working tree's tracked files, without [[Generated files|generated files]]. Staged and unstaged edits count locally, while review triage judges the pull request's diff from its merge base to its head. Untracked files do not count.
- **How lints differ from review classifiers:** lints judge the diff alone, so they need no issue, pull request, or forge access, and they run before a pull request exists. Review classifiers judge a pull request against its linked issue at the end.
- **Model choice:** lints pick their decision model as triage does (`--decision-model`, then the manifest's `[classifier]`, then the machine's `[decision].default`), so a `backend = "local"` project never reaches Jev. A project whose backend is `none` cannot run lints. The model is only connected when there are lints and a non-empty diff, so a run with nothing to judge needs no credentials.
- **Fallback:** `[lint] fallback` decides what judges when the project's model cannot be built (a missing `TYPESAFE_API_KEY`, say) or a call to it fails (a network or server error). With `"none"`, the default, the lints cannot run. With `"local"`, the machine's `[decision].default` judges instead when it names a local model, and the tally names that model and the project model's error. A model that answers is final, so a failing lint never falls back. Nothing falls back when `--decision-model` names a model, when the manifest names no backend (the machine's default already judges), or when the backend is `local`, so a local project never reaches Jev. Fallback applies to `egregore lint` and preflight only. Review triage judges lints with the model it chose for its classifiers and never falls back.
- **Guardrails:** once `.agents/lints/` exists, `egregore diagnose` fails `guardrail-coverage` unless `.agents/guardrails` covers it, so an agent cannot weaken a lint that judges its change. The `lints` check in `egregore diagnose` validates every lint, passes a repository without lints, and fails lints in a project whose backend is `none`.
- **In review triage:** once the fixed rules pass, review triage judges the lints in the checkout it reads, which is the default branch in CI, so a pull request cannot weaken its own lint, and guardrails already hold a pull request that edits `.agents/lints/`. The lints judge the same diff the review classifiers see, with the same decision model, in a separate request that carries only the diff, against `[lint].min_probability` rather than `[review].min_probability`. A failing lint does not hold the change. The `Review triage` status description names it after the verdict and any hold reasons, as in `May merge on its own; lint:comments failed (restates; passing choices 0.57, needs 0.60)`, giving the lint, its score, and its floor, and the daemon's verdict handover (see `egregore daemon run` under [[CLI reference|CLI and daemon subcommands]]) sends that description to the implementing agent, which fixes what the lint names and pushes. Lint feedback comes last in the description, so the 140-character cut can drop a lint but never a hold reason. The job summary lists the lints in their own section after the classifiers, the dry run prints a `lint:<name>` line for each, and the ledger never lists a lint among the held classifiers. An invalid lint, or lints in a project whose backend is `none`, means triage cannot classify. The commit status holds the change and names the failure, as it does when the classifiers cannot run. A repository without lints makes no extra model call.

`egregore lint [--base <ref>] [--repo-path <path>] [--decision-model <name>] [--config <path>]` prints one line per lint, such as `[PASS] comments  clean; passing choices 0.93` or `[FAIL] comments  restates; passing choices 0.12, needs 0.80`, giving the model's top choice and the probability mass on the lint's passing (`merges_on`) choices, then a tally naming the model. `--base` defaults to the manifest's `default_branch`. A repository without lints or with an empty diff passes with a line saying so. Exit codes:

| Code | Meaning |
|---|---|
| `0` | Every lint passed, or there was nothing to judge |
| `1` | At least one lint failed |
| `2` | The lints could not run due to an invalid lint or manifest, a git error, no decision model, or a model failure with no fallback to judge instead. Stderr gives the reason and says that review triage in CI will judge the lints |

The `preflight` hook and `egregore pr open` run the same lints against `origin/<base branch>`, the base a pull request's review triage diffs from, after the PR body checks pass. Locally the lints are advisory and never refuse the pull request, whether a lint fails or the lints cannot run. Preflight allows it and prints a notice marked advisory, carrying each lint's line and the tally, with the pointer that review triage names a failing lint in its verdict for the agent to fix, when the model judged. When the lints could not run, it carries the reason and says that review triage in CI will judge the lints, without pointing back to another local run. Only the PR body checks refuse. No CI job runs the lints because a `pull_request` job would expose the decision-model key to workflow edits in the pull request, so review triage, which runs from the default branch's workflow definition and already holds the key, judges them instead.

## See also

- [[Jev]]
- [[Generated files]]
- [[Local decision models]]
- [[triage review]]
- [[hook]]
- [[file and open]]
