---
summary: How hooks feed transcripts into the database incrementally, safely, and without ever failing the agent.
tags: [egregore/oneironautics]
---
# Session ingestion

Two hook entry points serve every harness:

```sh
oneironautics context <claude|pi|antigravity>   # session start
oneironautics ingest  <claude|pi|antigravity>   # as the transcript grows, and at the end
```

Each reads one JSON payload from stdin, takes the session id, transcript path, and working directory from it, and answers in the format its harness expects. The field names differ by harness. See [[Harness transcripts]].

## Session start

`context` registers the session row and replies with the instructions described in [[Searching the log]]. A session gets the instructions even when the log cannot be opened. A session row records the project it started in, and a later ingest never changes it.

The row also takes these values when the session is first logged:

| Column | Source |
|---|---|
| `started_at` | The time of the `context` hook, or the first transcript event when `ingest` creates the row |
| `issue` | `EGREGORE_ISSUE`, which the daemon sets in the terminal of each agent it launches for an issue, or else a `worktrees/issue-<n>` directory in `cwd` |
| `origin` | `egregore` when `EGREGORE_BOARD_SOCKET` or `EGREGORE_WINDOW` is set, or `TERM_PROGRAM` is `egregore`. Empty when `HC_TERMINAL_ID` alone is set. `outside` otherwise |

## Ingest

1. Look up the file's **watermark**, the byte offset already ingested. Antigravity names a transcript through the agent's environment directory, which changes between launches, so its watermark belongs to the file that the path resolves to.
2. Read from the watermark to the last newline. A line the agent is still writing is left for the next call.
3. Parse each complete line as JSON and drop lines that are not objects.
4. Turn records into events, and give each tool result the name of its tool by matching `call_id` against the calls in the same batch, or against earlier events in the database.
5. Mask the batch. See [[Secret masking]].
6. In one immediate transaction, append the events with the next `seq`, update the session's start and end times, store the batch's model requests, set the session's role if it has none, and advance the watermark.

Requests hold only counts, a model name, and a key, so they skip masking. A request whose key the session already holds is not stored again. The role comes from the first `user` event, as the Role section of [[Harness transcripts]] describes.

Ingestion stores requests only for transcript lines past the watermark. Sessions ingested before `requests` existed have no rows for their earlier lines.

Ingestion is idempotent: running it twice over the same file adds nothing.

## Concurrency

Hooks from several sessions run at once. The database uses WAL with a 5-second busy timeout. `open_log` upgrades an older log inside one `IMMEDIATE` transaction so concurrent first opens never race. Upgrading a large log takes longer than the busy timeout, so a hook that runs meanwhile can fail. Its watermark has not moved, so the session's next hook logs the same lines. Masking runs before the ingest transaction opens, so the transaction re-reads the watermark and skips the write when another ingest has already passed it.

## Failure behaviour

A hook never fails the agent. When ingestion or context building fails, including when masking cannot run, the hook appends the time, the hook, the harness, the session, and the reason to `memory-errors.log` beside `memory.db`, and sends the harness its normal reply. Harnesses hide what a successful hook prints, so the file is where to look when a session is missing from the log. If the file cannot be written, the report goes to stderr.

## Subagents and titles

Claude Code subagent transcripts become sessions of their own, listed with their parent. A harness title, when it provides one, is masked and stored on the session.

## See also

- [[oneironautics]]
- [[Harness transcripts]]
- [[Secret masking]]
- [[Memory data model]]
