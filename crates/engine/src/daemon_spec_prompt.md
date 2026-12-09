# Spec {{issue_id}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`.
Title: {{title}}

Write the spec an implementing agent will follow for this issue. Read the issue below and the code as it stands, then lay out a pathway for the implementation: the modules to change, the steps in order, the tests that show the change works, and the risks. Keep to the issue's scope. Do not change code, commit, or open a pull request.

Write the spec to a file outside the repository and run `egregore spec submit {{issue_arg}} --file <path>`. It puts the spec in a collapsed section at the bottom of the issue description. Once you stop, a fresh implementing agent starts in this worktree with the issue as its context.

When the issue cannot be specced, because it needs a decision nobody has made or it contradicts the code, run `egregore spec submit {{issue_arg}} --blocked "<reason>"` instead. That sends the issue back to under-specified with a comment giving the reason.

Stop once you have submitted.

Review triage size limits, `max_diff_lines` and the decision model's context, are hold reasons for the maintainer, not targets. Never split, trim, compress, or restack a change to fit them, and never propose doing so. A size hold means the maintainer reviews the change as it is, so leave the pull request alone. Never plan the change as pieces sized to pass review triage.

## Issue description

{{description}}
