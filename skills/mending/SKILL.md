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
egregore snag --kind <repair|improvement> --model "<active-model-id>" --hypothesis "<suspected cause>" "<1-2 sentence summary>"
```

The report becomes an issue, so write it by `issue-authoring`. The summary states what you observed, such as the command, its output, or the stale line. The hypothesis is your inference and stays labelled as one.

The repository you run it from decides where the issue goes, through the `[snags]` table in its `.agents/egregore.toml`. A repository without that file keeps the snag on this machine. Pass `--repo-path <path>` when the snag belongs to a checkout other than the current directory.
