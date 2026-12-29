---
name: pr-authoring
description: Use when creating or editing a PR.
---

# PR authoring

## First steps

Before opening a pull request (or a merge request on GitLab), run `egregore verify` until every check passes. It runs the project's `verify_cmd` and records the pass, so the `stop` hook does not repeat it. For changes with concurrency or timing sensitivity, run the test suite multiple times to catch flakes and run relevant benchmarks after tests pass. Fix regressions in tests, lints, and hooks, and note any benchmark regressions in the pull request description. Run a comment sweep to ensure comments follow `AGENTS.md`, `humanize`, and `humanize-technical`. Then, run a sweep to ensure the code also follows these standards. Finally, run mutation testing on the diff to ensure that tests fail when the code is changed.

## Authoring

- Derive the pull request title from the linked issue.
- Link the issue in the pull request body using `Closes #<number>` (or `Closes <KEY-123>` for key-based trackers, or `Fixes ...`).
- The tracked issue is authoritative. Review triage holds a pull request that departs from it in substance, whether or not `## Divergences` declares the departure.
- Apply `humanize` and `humanize-technical` to the description.
- Do not write pull requests in first person.
- Review triage holds (`Requires maintainer review: Classifier held diff`, `max_diff_lines`, and decision-model context limits) route the pull request to the maintainer. Never split, trim, compress, restack, or revert in-scope work to clear a classifier or size hold. Fix code only when a verdict names a fixed-rule failure. A failed `Lints` status is yours to fix.

Template:

```markdown
Closes <<key>>

# Description
<<A brief summary for human consumption. Target audience is a tired engineer who is working in an agentic way and may not have the full context or history of the change.>>

## Divergences
<<Behaviour the change adds that no acceptance criterion asked for.>>
<<Include why any criteria was changed or dropped in this section.>>

# Testing
## Suite
<<Notes on added tests and commands run>>
## Benchmarks
<<Notes on benchmarks run, or "Not applicable.">>

# Reversion
[Steps to revert the change, or confirm reverting the merge commit is sufficient]

# Detail Log

<details>
  <summary><<Short tagline summarizing the change>></summary>

  # Detail
  <<Full technical description of the change.>>

  # Changelog
  <<Detailed list of file and behavior changes>>
</details>
```

## Report

After opening the pull request, report what changed and what was verified in the session window.

## Waiting for the checks

If the task needs the result of the `CI` workflow on GitHub, watch that workflow's run for the pushed commit:

```sh
gh run watch --exit-status --compact "$(gh run list --workflow CI --commit "$(git rev-parse HEAD)" --limit 1 --json databaseId --jq '.[0].databaseId')"
```

- Do not use `gh pr checks --watch`. It also waits for `Mutation testing`, which can run for more than 20 minutes after `CI` ends.
- Do not add `--required` to it. The command fails until the `CI` job starts, which is after the other jobs end.
- Read the `Mutation testing` result once with `gh pr checks` before you report. If it is still running, say so in the report instead of waiting.

## On editing

- Keep the brief concise.
- Keep details inside `<details>` synchronized with the sections above it.
- Give any added scope its own subheading under `# Description`.
