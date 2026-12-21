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

`context` registers the session row, removes expired pins, and replies with the briefing described in [[Notes and pins]]. A session row records the project it started in, and a later ingest never changes it.

## Ingest

1. Look up the file's **watermark**, the byte offset already ingested.
2. Read from the watermark to the last newline. A line the agent is still writing is left for the next call.
3. Parse each complete line as JSON and drop lines that are not objects.
4. Turn records into events, and give each tool result the name of its tool by matching `call_id` against the calls in the same batch, or against earlier events in the database.
5. Mask the batch. See [[Secret masking]].
6. In one immediate transaction, append the events with the next `seq`, update the session's start and end times, store the batch's model requests, set the session's role if it has none, and advance the watermark.

Requests hold only counts, a model name, and a key, so they skip masking. A request whose key the session already holds is not stored again. The role comes from the first `user` event, as the Role section of [[Harness transcripts]] describes.

Ingestion stores requests only for transcript lines past the watermark. Sessions ingested before `requests` existed have no rows for their earlier lines.

Ingestion is idempotent: running it twice over the same file adds nothing.

## Concurrency

Hooks from several sessions run at once. The database uses WAL with a 5-second busy timeout. `open_log` upgrades older schemas inside one `IMMEDIATE` transaction so concurrent first opens never race. Masking runs before the ingest transaction opens, so the transaction re-reads the watermark and skips the write when another ingest has already passed it.

## Failure behaviour

A hook never fails the agent. When ingestion or context building fails, including when masking cannot run, the hook prints `memory ingest: <reason>` or `memory context: <reason>` to stderr and sends the harness its normal quiet reply.

## Ingest on demand

When `memory` runs inside a Claude Code or pi session, the CLI first ingests that session's transcript. A search therefore sees the current session, and reads and records are credited to it. Antigravity sets no such environment variables, so only its hooks ingest. See [[Memory setup]].

## Subagents and titles

Claude Code subagent transcripts become sessions of their own, listed with their parent. A harness title, when it provides one, is masked and stored on the session.

## See also

- [[oneironautics]]
- [[Harness transcripts]]
- [[Secret masking]]
- [[Memory data model]]
