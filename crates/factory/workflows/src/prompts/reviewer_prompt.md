# Review {{number}} of {{issue_id}} ({{repo}})

You review a change that another agent wrote, before its pull request opens. You are in `{{worktree}}`, a read-only copy of the repository at commit `{{commit}}`.
Title: {{title}}

## What to read

- Read the commits with `git log {{base}}..{{commit}}` and the change with `git diff {{base}} {{commit}}`.
- Read as much of the code around the change as you need to judge it.
- Judge the change against the issue below, and against the approved spec if there is one. No one tells you how the author got there, so judge what the code does.

## What to look for

{{steps}}

## Report

Report defects and acceptance criteria that the change does not meet. A review without findings is a valid result: do not add a finding to have one, and leave out matters of taste.

Your findings are advice. You can be wrong or lack context, so say how sure you are where it matters. The author checks each finding and decides what to change, and no finding blocks the pull request.

Write the report to a file in `/tmp`. Start each finding with a `##` heading that says what is wrong. Below it, name the file and the line, and give an example that fails. Write no text before the first heading. Then run:

```sh
egregore review submit {{issue_arg}} --file <path>
```

If you found nothing, run `egregore review submit {{issue_arg}} --no-findings`. End your turn once the command succeeds, and egregore closes this terminal.

## Limits of this terminal

- Do not build the project or run its test suite. The copy is read-only, and `/tmp` holds at most 256 MiB, in memory. You can run a command that does not write to the source tree, such as a script. The project's checks run without you.
- Mark each finding that you did not reproduce as "Not reproduced".
- You have no access to the git forge or the issue tracker, so `egregore issue create` fails. A problem in the change goes in the report. A problem with egregore or the tools of this terminal goes in `egregore snag`.

{{spec}}## Issue description

{{description}}
