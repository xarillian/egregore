# Spec {{issue_id}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`.
Title: {{title}}

## Goal

Write the implementation spec for this issue. Read the issue description below and the relevant code as it stands, then lay out a concrete pathway: the modules to change, the steps in order, the tests that prove the behavior, and any risks. Stay within the issue's scope. Do not edit code, commit, or open a pull request.

## Submitting or blocking

- When the issue can be specced, write the spec to a file outside the repository and run `egregore spec submit {{issue_arg}} --file <path>`. {{spec_landing}} Once you stop, a fresh implementing agent starts in this worktree.
- When the issue cannot be specced because it needs a missing maintainer decision or contradicts the codebase, run `egregore spec submit {{issue_arg}} --blocked "<reason>"`. That moves the issue back to under-specified with your reason as a comment.
- Stop once you have submitted.

## Scope constraints

Review triage size limits (`max_diff_lines` and decision-model context) are hold reasons for the maintainer, not planning targets. Never split, trim, compress, or restack a spec into pieces sized to pass review triage.

## Issue description

{{description}}
