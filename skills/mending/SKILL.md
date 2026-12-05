---
name: mending
description: >-
  MANDATORY on unexpected tool failure, command error, stale or misleading docs, host quirks, user correction, an external API or tool fails, the agent realizes their data is outdated or incorrect, or a better approach is discovered for a recurring task. Use BEFORE proposing fixes, retrying commands, or finding workarounds.
---

# Mending
Record friction with `egregore snag report` so Egregore's self-repair and self-improvement loops can diagnose patterns and file or fix issues automatically.

## When to record
Default to recording. Workarounds hide broken setups. Log first, work around second.

**Record when:**
- A tool, command, or API fails unexpectedly due to setup, schema, or permissions.
- Repository docs (`AGENTS.md`, `CLAUDE.md`, `SPEC.md`, or a skill) give a stale path, flag, or API signature.
- The host environment shows an unexpected OS, shell, `PATH`, or sandbox quirk.
- The user corrects an approach that contradicted written instructions, or you find a noticeably cleaner workflow for a recurring task.

**Do not record:**
- Typos in a filename or command you typed.
- Expected failures while developing a new feature or test.
- Secrets, tokens, passwords, or private environment values. Redact them before recording.

## Workflow
1. Confirm the snag qualifies under the rules above.
2. Submit the snag before retrying or working around the issue:

```sh
egregore snag report --kind <repair|improvement> --model "<active-model-id>" --hypothesis "<suspected cause or fix>" "<1-2 sentence summary>"
```

Until `egregore snag report` is active in your environment, record the snag in the session's final report or `~/.agents/skills/mending/scripts/mending.sh` if present.
