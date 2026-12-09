---
summary: How each supported harness names its hook fields and how its transcript records become events.
tags: [egregore/oneironautics]
---
# Harness transcripts

Each harness writes transcripts differently. A **harness adapter** per program turns its records into the same `events` rows. Adding a harness means adding one adapter and one `--harness` value.

## Event kinds

| Kind | Meaning |
|---|---|
| `user` | A message the person typed |
| `assistant` | The agent's visible reply |
| `thinking` | The agent's reasoning text, when the harness records it |
| `tool_call` | A tool invocation. `tool` names it, `call_id` links it, and `content` is its arguments as JSON |
| `tool_result` | A tool's output, with the `tool` and `call_id` of its call |
| `skill` | A skill's text loaded into a Claude Code session; `tool` holds the skill name |
| `harness` | Other messages the harness injected, such as reminders |

## Claude Code

| Item | Value |
|---|---|
| Hook payload | `session_id`, `transcript_path`, `cwd` |
| Reply to `context` | JSON with `hookSpecificOutput.additionalContext` |
| Environment detection | `CLAUDE_CODE_SESSION_ID`, with the transcript found under `~/.claude/projects/*/<id>.jsonl` |
| Subagents | `<session>/subagents/*.jsonl` become sessions named `<id>/<stem>` with the parent recorded |
| Title | The last `custom-title` record |

The adapter skips compact summaries and virtual messages. It keeps a queued prompt only when a human wrote it. Messages the harness injected (`isMeta`) become `skill` events when they open a skill, and `harness` events otherwise.

## pi

| Item | Value |
|---|---|
| Hook payload | `session_id`, `transcript_path`, `cwd` |
| Reply to `context` | The context as plain text |
| Environment detection | `PI_SESSION_ID` and `PI_SESSION_FILE` |

The adapter reads `message` records. Assistant content blocks of type text, thinking, and tool call become `assistant`, `thinking`, and `tool_call` events.

## Antigravity

| Item | Value |
|---|---|
| Hook payload | `conversationId`, `transcriptPath` (a leading `~` is expanded), and `cwd` or the first of `workspacePaths` |
| Reply to `context` | JSON with `injectSteps`, carrying a system message |
| Reply to `ingest` | `{}`, or `{"decision":"allow"}` for a `Stop` event |
| Environment detection | None |

The adapter keeps only records whose source is `USER_EXPLICIT` or `MODEL`. It prefers `transcript_full.jsonl` beside the given transcript when that file exists and the given one has not been ingested yet. It reads the session title from `annotations/<id>.pbtxt` beside the `brain/` directory. A tool call's id is its step index plus one, so a result matches the call before it.

## See also

- [[Session ingestion]]
- [[Memory data model]]
- [[Harnesses]]
- [[oneironautics]]
