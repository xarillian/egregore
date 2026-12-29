---
summary: Judges a pull request against fixed rules and classifiers, and posts the Review triage status.
tags: [egregore/commands]
---
# triage review

Usage: `egregore triage review <owner/repo> --pr <number> [--dry-run] [--decision-model <name>] [--config <path>]`

Checks out the target repository's default branch so a PR cannot alter the rules, classifiers, or guardrails judging it. Fast-paths to `success` when the maintainer approved the exact head SHA. An approval is the only maintainer sign-off. Each approval covers one head SHA, so a new commit needs a new approval. `egregore:bypass` signs off nothing. On GitLab, review triage reads the merge request's approvals from the API and counts an approval only when it is newer than the merge request's latest version, so the check needs no paid approval rule. Otherwise enforces fixed rules (a fork pull request requires post-push `egregore:review`, CI succeeded on head, code lines within `max_diff_lines`, no `.agents/guardrails` or `.agents/protected` edits, no model attribution in its commits or description unless its [[#Model attribution marker|marker]] allows it, linked tracker issue present, and optional `review_rules_cmd` passes), runs the chosen decision model, Jev by default, against `.agents/classifiers/review/*.yml`, posts the `Review triage` commit status on the head commit, and turns off the forge's auto-merge on a pull request it holds. It never turns auto-merge on: the daemon merges passing pull requests (see [[Merge queue|Merging, branch updates, and conflicts]]), and turning it off on a hold keeps a pull request queued for auto-merge earlier from merging around the daemon. The status carries the verdict and its hold reasons in its 140-character description and links to the triage run, whose job summary holds the action-first summary: each hold reason, the classifier scores, and how to override. Unlike a check run, which GitHub files into whichever check suite the commit already has and hides with that suite, a commit status always shows in the merge box.

A pull request whose head branch lives in the base repository is internal. Only the maintainer and the agent identity can push branches there. A pull request from a fork, or from a deleted fork, needs the maintainer's `egregore:review` label after its latest push. GitHub compares `head.repo` with `base.repo`, and GitLab compares `source_project_id` with `target_project_id`.

On GitHub, the daemon's merge queue and verdict hand-over accept a `Review triage` status only when `github-actions[bot]` created it. A status that anyone else posts, the agent identity included, counts as no verdict, whatever its state.

## Size count

The size rule counts the lines a change adds or removes outside [[Generated files|generated files]] and outside the paths `[review] size_exclude` lists, which by default are test and documentation files: `**/tests/`, `crates/integration/`, `**/*_test.rs`, `**/tests.rs`, and `**/*.md`. Rust's inline `#[cfg(test)]` modules still count as code. A file whose path the diff header does not give plainly, such as a quoted path, counts as code. The patterns use the `.agents/guardrails` syntax: an exact path, a `dir/` prefix, a leading `**/` for any depth, and `*` for any run of characters within one path component. There is no `?`, no `[...]`, and no `**` past the start. The hold gives both counts, such as `changes 1177 code lines (2196 in all), over the limit of 1500, so the maintainer reviews it`. The classifiers still judge the whole diff, tests included. `max_diff_lines = 0` turns the size hold off: review triage holds no change for its size, `size_exclude` has no effect, and the dry run and job summary say `Size limit off`. A missing key means 500 lines. With the hold off, a very large diff still goes to the classifiers.

## Size holds

Size limits are hold reasons for the maintainer, not targets. A change is as big as its issue needs, and it goes to review whole. Nothing in review triage asks the author to make it smaller. The implementing, spec, and CI repair prompts and the `implementation-flow` and `pr-authoring` skills tell agents never to split, trim, compress, or restack a change to fit `max_diff_lines` or the decision model's context, and never to propose doing so.

Review triage measures size in two places. The fixed rule `max_diff_lines` holds a change whose code lines exceed it. The decision model refuses a request too large for its context. Jev answers HTTP 400 with `max_tokens_exceeded`, and a [[Local decision models|local decision model]] estimates the request before it starts and refuses one larger than its context. Review triage holds that change with `action_required` and a reason that names its size and the model, such as `changes 1036 code lines (1210 in all), more than Jev can judge in one request, so the maintainer reviews it`. Review triage treats it like any fixed rule's hold. It turns off auto-merge, records the hold in the ledger, and concludes the triage job, and the dry run exits `1`. Every other failure of the decision model still reports that review triage could not classify.

## What holds

Review triage holds a pull request for the maintainer when an external author's push lacks `egregore:review`, CI has not passed, its code lines exceed a nonzero `max_diff_lines`, it changes guardrail or protected paths, it carries model attribution that no [[#Model attribution marker|marker]] allows, it names no tracked issue, `review_rules_cmd` finds something, the diff is too large for the decision model, a review classifier (`diff`, `guardrail_enforcement`, `runtime_panics`, `secret_handling`, or `untrusted_execution`) holds it, or the classifiers cannot run.

Review triage does not judge [[Decision-model lints|lints]]. The `Lints` job of the same workflow runs `egregore triage lints <owner/repo>` and posts their own status.

## Model attribution marker

Review triage runs on the default branch with no machine config, so it cannot read an agent's [[Agent environments#Model attribution|`model_attribution`]]. When the setting is on, [[file and open|`egregore pr open`]] writes `<!-- egregore:model-attribution allowed -->` on a line of its own in the pull request body.

- A marker line quoted in a fenced code block does not count.
- The marker lifts only the model attribution hold. Every other fixed rule and classifier runs unchanged.
- The marker counts only on an internal pull request. On a pull request from a fork or a deleted fork, it lifts nothing.
- When the marker lifts a hold, the job summary and `--dry-run --pr` name each attribution line under `Model attribution allowed by the marker in the pull request body:`. The commit status description does not change. A maintainer approval reads no diff, so it shows no note.

An agent whose setting is off could type the marker into a pull request body, for example with `gh pr edit`. The marker does not enforce the setting. The check on the agent's commits does, and the marker allows nothing but attribution lines.

A pull request lacks the marker when `gh pr create` opened it, when it was opened before the setting was turned on, or when an edit removed the line. Review triage holds its attribution. A marker stays on an open pull request after the setting is turned off.

## Stale runs

The `workflow_run` trigger names the commit CI finished on. When that commit is no longer the head of an open pull request, because the pull request merged, closed, or took a newer push while CI ran, review triage posts no status, records nothing, prints `Review triage skipped: commit <sha> is no longer the head of an open pull request`, and exits `0`. The run for the newer head judges the pull request.

## Dry run

`--dry-run` decides the same verdict and prints it in the lint format instead of publishing a commit status, comment, label, auto-merge change, or ledger row. It still fetches the pull request's refs into the checkout. It exits `0` when the change may merge on its own, `1` when triage holds it, and `2` when triage cannot run.

Without `--pr` or `--head-sha`, the dry run reviews the working tree as if a pull request carried its change: everything since the merge base of `--base` (the manifest's `default_branch` by default) and `HEAD`, uncommitted edits to tracked files included, read by the same function `egregore lint` uses. It runs the fixed rules that need no pull request (`max_diff_lines`, guardrail and protected paths, model attribution in the commits and the description unless the session's `model_attribution` is on, `review_rules_cmd`, a named issue) and the review classifiers. The issue comes from `--issue`, or from the branch name or `--description <file>`, which stands in for the PR body. The dry run connects to the tracker only when a classifier reads that issue, so a change that names none is held without tracker credentials. Maintainer sign-off, CI, and the external-contributor label need a pull request, so the dry run skips them and says so, and the classifiers see an empty PR title. When the session's `model_attribution` is on, the dry run names each attribution line it let through under ``Model attribution allowed by this session's `model_attribution` setting:``. It chooses the decision model the way published triage does, so a `local` project never reaches Jev.

## Machine defaults do not apply

Review triage in CI reads only the repository. `egregore triage review`, with or without `--dry-run`, reads the manifest the same way, so a run by hand reaches the verdict CI reaches. The machine config's [[Machine config#Defaults for every project|`[defaults]`]] therefore have no effect on review triage:

- `[defaults.review] max_diff_lines` and `size_exclude` change no size hold.
- `[defaults.classifier] backend` changes no review verdict. A project whose code must not reach Jev names `backend = "local"` in its own manifest.
- `[defaults.review] min_probability` still applies to [[triage issue]], which the daemon runs on this machine.

## See also

- [[Jev]]
- [[triage issue]]
- [[Decision-model lints]]
- [[Generated files]]
- [[Merge rule]]
- [[Merge queue]]
- [[Local decision models]]
