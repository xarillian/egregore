---
summary: How agents search memory.db with read-only SQL, a word index, and an exact-string index.
tags: [egregore/oneironautics]
---
# Searching the log

`oneironautics query "<sql>"` is the only way to read `memory.db`. A starting session receives `oneironautics/src/prompts/MEMORY_INSTRUCTIONS.md` with its project filled in, which gives the tables, the searches, and two example queries.

## Two indexes

| Search | SQL | Matches |
|---|---|---|
| Words | `events_fts MATCH websearch('spec review')` | Events with every word, in any form that shares its stem |
| Exact strings | `events_exact.content LIKE '%is_aeon_terminal%'` | Events with that string, without regard to ASCII case |

The `rowid` of both tables is `events.id`. `events_exact` is a trigram index, so it speeds up only patterns with at least three characters in a row.

`websearch(text)` turns web-search syntax into an FTS5 expression, so punctuation such as `issue-352` never causes a syntax error:

- Plain words must all match.
- `"quoted words"` match as a phrase.
- `or` matches either side.
- A leading `-` excludes a word or phrase.
- A trailing `*` matches a prefix (`work*` matches `worktree`).

A query with no included term matches nothing.

## What a query returns

- Rows print as one JSON object per line, or `[no rows]`.
- A statement without a `LIMIT` returns 10 rows and says when there are more.
- Output stops at 40,000 characters and says how many are left.
- A statement stops after 10 seconds.
- An unknown table or column is answered with the columns of every table that agents use.

## What a query cannot do

The database opens read-only, and an authorizer allows only reads, functions, recursive queries, and the pragmas `table_info`, `table_xinfo`, `foreign_key_list`, `index_list`, and `data_version`. The authorizer also refuses `ATTACH` and `VACUUM INTO`, which a read-only connection would let write other files.

## See also

- [[Memory data model]]
- [[Dreams and notes]]
- [[memory CLI]]
- [[divining]]
