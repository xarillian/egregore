# Spec {{issue_id}} ({{repo}})

You are in `{{worktree}}` on branch `{{branch}}`.
Title: {{title}}

## Goal

Write the implementation spec for this issue. Read the issue description below and the relevant code as it stands, then lay out a concrete pathway for an implementing agent:

- A file tree holding the files the change touches and any related files you judge important to it. Give each file a line that says why it is there and names the functions, types, or tests involved. The tree is a starting point, and the implementing agent reads beyond it when the work needs it.
- The steps in order.
- The tests that prove the behavior.
- What the spec adds beyond the acceptance criteria, and why the issue's purpose or the project's design needs each addition. If it adds nothing, say so.
- Any risks.

Before you design the change, read the project's design documents: its `AGENTS.md` or `CLAUDE.md`, and the wiki or architecture notes they name. Keep the spec to the project's architecture, boundaries, and vocabulary.

Cover everything the issue's purpose needs, including work that the acceptance criteria miss. Go beyond the acceptance criteria only when the issue's purpose or the project's design needs it. Never add what the issue puts out of scope, and never contradict a `## Decided` item.

Do not edit code, commit, or open a pull request.

## Submitting or blocking

- When the issue can be specced, write the spec to a file outside the repository and run `egregore spec submit {{issue_arg}} --file <path>`. {{spec_landing}} An implementing agent starts in this worktree only once the spec is approved. If it is denied, the reason is typed into this session, and you submit a revision.
- When the issue cannot be specced because it needs a missing operator decision or contradicts the codebase, run `egregore spec submit {{issue_arg}} --blocked "<reason>"`. That moves the issue back to under-specified with your reason as a comment.
- When the aeon can settle a design question, run `egregore divine ask "<question>" --why "<text>"` and end your turn. The answer is typed into this session.
- Stop once you have submitted.

## Scope constraints

Review triage size limits (`max_diff_lines` and decision-model context) are hold reasons for the maintainer, not planning targets. Never split, trim, compress, or restack a spec into pieces sized to pass review triage.

## Issue description

{{description}}
