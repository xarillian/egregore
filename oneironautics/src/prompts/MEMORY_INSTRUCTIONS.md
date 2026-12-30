## Session memory

Every past agent session on this machine is logged, across Claude Code, Antigravity, and pi. The log records what those agents were told, what they said, and what their tools returned. It is a record of events and not of what is true: an agent may have been wrong, and the code may have changed since.

Search it with read-only SQL when earlier work may bear on yours, and before you ask the user about something an earlier session may have settled:

```sh
oneironautics query "<sql>"
```

A query without a `LIMIT` returns 10 rows. The log fills itself, so there is nothing for you to save. The current project is `{{project}}`.

### Tables

- `sessions(id, harness, project, cwd, title, role, parent_session_id, started_at, ended_at, issue, origin)`. `issue` is such as `#632`, or a Linear identifier such as `OPS-7`, or `NULL`. `origin` is `egregore` or `outside`, or `NULL` when unknown.
- `events(id, session_id, seq, at, kind, tool, call_id, content, outcome)`. `kind` is `user`, `assistant`, `tool_call`, `tool_result`, `skill`, or `harness`. `outcome` is `succeeded` or `failed` on a `tool_result`, or `NULL` when the harness did not say. Times are UTC.
- `requests(id, session_id, request_key, at, model, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens)`

### Search

- **Words:** `events_fts MATCH websearch('...')`. Every word must match. `websearch` also takes `"a phrase"`, `or`, `-word`, and `word*`.
- **Exact strings,** such as an identifier, a path, or an error message: `events_exact.content LIKE '%...%'`, with at least three characters.

The `rowid` of both tables is `events.id`.

Find which sessions discuss something, with the best match from each:

```sql
WITH hits AS (SELECT rowid AS id, rank FROM events_fts WHERE events_fts MATCH websearch('spec review timeout'))
SELECT min(hits.rank) AS best, e.id, e.session_id, e.at, e.kind, substr(e.content, 1, 300) AS text
FROM hits JOIN events e ON e.id = hits.id
GROUP BY e.session_id ORDER BY best
```

Most matches are tool output. Add `WHERE e.kind IN ('user', 'assistant')` for what was said.

Read the events around event 1234:

```sql
SELECT e.id, e.at, e.kind, e.tool, substr(e.content, 1, 1000) AS text
FROM events e JOIN events focus ON focus.id = 1234
WHERE e.session_id = focus.session_id AND e.seq BETWEEN focus.seq - 5 AND focus.seq + 5
ORDER BY e.seq LIMIT 11
```
