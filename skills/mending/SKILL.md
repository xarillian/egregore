---
name: mending
description: >-
  MANDATORY on unexpected tool failure, command error, stale or misleading docs, host quirks, user correction, an external API or tool fails, the agent realizes their data is outdated or incorrect, or a better approach is discovered for a recurring task. Use BEFORE proposing fixes, retrying commands, or finding workarounds.
---

# Mending
Record friction with `egregore snag` so Egregore's self-repair and self-improvement loops can diagnose patterns and file or fix issues automatically.

## When to record
Default to recording. Workarounds hide broken setups. Log first, work around second.

**Record when:**
- A tool, command, or API fails unexpectedly due to setup, schema, or permissions.
- Repository docs (`AGENTS.md`, `CLAUDE.md`, project specs, or a skill) give a stale path, flag, or API signature.
- The host environment shows an unexpected OS, shell, `PATH`, or sandbox quirk.
- A tool the work needs is missing: `command not found`, not installed, or installed but not on `PATH`. Record it even when you can install it or work without it.
- A command, subcommand, flag, or path you guessed does not exist, even when the error names the right one. The guess shows what the tool should accept or what the instructions should have said.
- The user corrects an approach that contradicted written instructions, or you find a noticeably cleaner workflow for a recurring task.

**Do not record:**
- Misspellings of a command or filename you already knew.
- Expected failures while developing a new feature or test.
- Secrets, tokens, passwords, or private environment values. Redact them before recording.

## Workflow
1. Confirm the snag qualifies under the rules above.
2. Submit the snag before retrying or working around the issue:

```sh
egregore snag [--project <owner/repo>] --kind <repair|improvement> --model "<active-model-id>" --hypothesis "<suspected cause>" "<1-2 sentence summary>"
```

The report becomes an issue, so write it by `issue-authoring`. The summary states what you observed, such as the command, its output, or the stale line. The hypothesis is your inference and stays labelled as one.

Report the snag to the project that it is about:

- **The project you work in:** pass no `--project`.
- **Another project, such as egregore itself:** pass `--project <owner/repo>`, the name of that project in the machine config. If the name is unknown, the command fails and prints the known ones.
- **No project, such as a rate limit of `gh`:** pass `--no-issue`. The snag stays in the local ledger.

The `[snags]` table in that project's `.agents/egregore.toml` decides where the issue goes. A project without that file keeps its snags in the local ledger.
