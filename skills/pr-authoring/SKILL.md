---
name: pr-authoring
description: Use when creating or editing a PR.
---

# PR Authoring

## First Steps
Before opening a PR, run the project's verification command (for example `cargo xtask` or `cargo test`) until every check passes. For changes with concurrency or timing sensitivity, run the test suite multiple times to catch flakes and run relevant benchmarks after tests pass. Fix regressions in tests, lints, and hooks, and note any benchmark regressions in the PR description. Do a comment sweep and ensure comments adhere to `AGENTS.md`, `humanize`, and `humanize-technical`.

Create a PR.

## Authoring
- Derive the PR title from the linked GitHub issue.
- Link the issue in the PR body using `Closes #<number>` (or `Fixes #<number>`).
- The GitHub issue is authoritative: review triage holds a pull request that departs from it in substance, whether or not `## Differences from the issue` declares the departure.
- Apply the `humanize` and `humanize-technical` skills to the description.
- Do not write PRs in first person.
- Assign the PR to the repository maintainer.
- Bump the `version` file as `AGENTS.md` describes, and state the bump and its reason in `# Description`.
- Review triage size limits, `max_diff_lines` and the decision model's context, are hold reasons for the maintainer, not targets. Never split, trim, compress, or restack a change to fit them, and never propose doing so. A size hold means the maintainer reviews the change as it is, so leave the pull request alone.

Template:

```markdown
Closes #<number>

# Description
[Brief summary of the change and why it exists]

## Differences from the issue
[Where the change departs from the GitHub issue, and why; "None." when it does not]

# Testing
## Suite
[Notes on added tests and commands run]
## Benchmarks
[Notes on benchmarks run, or "Not applicable."]

# Reversion
[Steps to revert the change, or confirm reverting the merge commit is sufficient]

# Detail Log

<details>
  <summary>[Short tagline summarizing the change]</summary>

  # Detail
  [Full technical description kept in sync with the summary above]

  # Changelog
  [Detailed list of file and behavior changes]
</details>
```

## Report
After opening the PR, report what changed and what was verified in the session window.

## On Editing
- Keep the brief concise.
- Keep details inside `<details>` synchronized with the sections above it.
- Give any added scope its own subheading under `# Description`.
