---
summary: How each supported harness names its hook fields and how its transcript records become events.
tags: [egregore/oneironautics]
---
# Harness transcripts

Each harness writes transcripts differently. The shared parsers live in `crates/harness/adapters` (with shared types in `crates/harness/core`), so both `oneironautics` and the `egregore` factory use one implementation per harness. For the [[Stall watch]], the factory reads when a session last acted and, when it stops a stalled agent, the agent's last message. Adding a harness means adding one adapter and one harness variant.

## Event kinds

| Kind | Meaning |
|---|---|
| `user` | A message the person typed |
| `assistant` | The agent's visible reply |
| `tool_call` | A tool invocation. `tool` names it, `call_id` links it, and `content` is its arguments as JSON |
| `tool_result` | A tool's output, with the `tool` and `call_id` of its call |
| `skill` | A skill that the session loaded. `tool` holds the skill name. `content` holds the skill's text on Claude Code, and the path of its `SKILL.md` on pi and Antigravity |
| `harness` | Other messages the harness injected, such as reminders |

No adapter keeps the agent's thinking.

## Tool outcomes

A `tool_result` event has the outcome that its harness reports for the call:

| Harness | `failed` | `succeeded` |
|---|---|---|
| Claude Code | The result block has `is_error: true` | Any other result block |
| pi | The record has `isError: true` | `isError: false` |
| Antigravity | The step's status is `ERROR` or `INVALID`, or its command exits non-zero | The status is `DONE` |

A result that gives neither has no outcome.

## Claude Code

| Item | Value |
|---|---|
| Hook payload | `session_id`, `transcript_path`, `cwd` |
| Reply to `context` | JSON with `hookSpecificOutput.additionalContext` |
| Environment detection | `CLAUDE_CODE_SESSION_ID`, with the transcript found under `~/.claude/projects/*/<id>.jsonl` |
| Subagents | `<session>/subagents/*.jsonl` become sessions named `<id>/<stem>` with the parent recorded. Ingestion leaves out the agents of a workflow, in `subagents/workflows/<id>/` |
| Title | The last `custom-title` record |
| Usage | `message.usage` of an `assistant` record: `input_tokens`, `cache_read_input_tokens` (cache read), `cache_creation_input_tokens` (cache write), `output_tokens`, with `message.model` |
| Request key | `message.id` |

The adapter skips compact summaries and virtual messages. It keeps a queued prompt only when a human wrote it. Messages the harness injected (`isMeta`) become `skill` events when they open a skill, and `harness` events otherwise.

Claude Code writes one response on several lines that share a `message.id` and repeat its usage. Ingestion keeps one request per `message.id`, also when the lines fall in two ingest batches. Records with model `<synthetic>` carry zero usage and are not model requests, so the adapter skips them.

## pi

| Item | Value |
|---|---|
| Hook payload | `session_id`, `transcript_path`, `cwd` |
| Reply to `context` | The context as plain text |
| Environment detection | `PI_SESSION_ID` and `PI_SESSION_FILE` |
| Usage | `message.usage` of an assistant `message` record: `input`, `cacheRead`, `cacheWrite`, `output`, with `message.model`. `cost` is not read |
| Request key | The record `id`, or `message.responseId` when `id` is missing |

The adapter reads `message` records. The hook payload comes from Egregore's own extension, and it leaves out `transcript_path` for a session that pi does not save. Assistant content blocks of type text and tool call become `assistant` and `tool_call` events. A `read` call on `skills/<name>/SKILL.md` also becomes a `skill` event, because pi loads a skill by reading its file.

## Antigravity

| Item | Value |
|---|---|
| Hook payload | `conversationId`, `transcriptPath` (a leading `~` is expanded, and links are resolved), and `cwd` or the first of `workspacePaths` |
| Reply to `context` | JSON with `injectSteps`, carrying a system message |
| Reply to `ingest` | `{}`, or `{"decision":"allow"}` for a `Stop` event |
| Environment detection | None |
| Usage | A record that carries `input_tokens`: `input_tokens`, `cache_read_tokens`, `output_tokens`, and `model`. Antigravity records no cache writes, so cache write is 0 |
| Request key | `step_index` |

`input_tokens` is the uncached part of the prompt and `cache_read_tokens` the cached part. `PLANNER_RESPONSE` steps carry usage. So do `CHECKPOINT` steps, the compaction summary, which name no model and are stored with an empty model. Both `transcript.jsonl` and `transcript_full.jsonl` carry usage.

The adapter keeps only records whose source is `USER_EXPLICIT` or `MODEL`. It prefers `transcript_full.jsonl` beside the given transcript when that file exists and the given one has not been ingested yet. It reads the session title from `annotations/<id>.pbtxt` beside the `brain/` directory. A tool call's id is its step index plus one, so a result matches the call before it. A `read_file` call on `skills/<name>/SKILL.md` also becomes a `skill` event.

## Role

A transcript does not name its session's role. Ingestion reads it from the first line of the session's first `user` event, after it strips leading whitespace and a leading `<USER_REQUEST>`. The first lines are the headings of the daemon's launch prompts:

| First line starts with | Role |
|---|---|
| `# Spec ` | `spec` |
| `# Implement ` | `implement` |
| `# Repair Failed CI` | `ci-repair` |
| `# Answer Review Triage` | `ci-repair` |
| `# Continue the Repair` | `ci-repair` |
| `# Resolve Conflicts` | `conflict-repair` |
| `# Answer comments on` | `comment-handover` |

Any other first line gives `other`. The role is set once and does not change, except in the sessions of the aeon and of archons.

The aeon transcript does not open with its prompt heading:

- Claude Code receives the aeon prompt as a system prompt and has no first message. Its session file holds the record `{"type":"agent-name","agentName":"egregore-aeon"}` (and ingestion also recognizes older `egregore-demiurge` transcripts). When ingestion reads either record, it sets the role `aeon` and replaces `other`, because the first user message of the aeon is the operator's own text.
- Antigravity and pi receive the prompt in the context file of their [[Agent environments|environment]] and have no first message either. Nothing in their session files names the aeon, so its sessions there get the role `other`. Older sessions hold the prompt in their first message, and a first user message with the line `# Egregore Aeon` (or legacy `# Egregore Demiurge`) anywhere gives `aeon`.

An archon's session opens with a wake envelope, which names no role. The daemon sets `EGREGORE_ARCHON` to the archon's name in its environment. When ingestion runs with that variable, it sets the role `archon:<name>` and replaces `other`. A session that was saved as `other` before this rule changes only when ingestion reads more of it.

## See also

- [[Session ingestion]]
- [[Memory data model]]
- [[Harnesses]]
- [[oneironautics]]
