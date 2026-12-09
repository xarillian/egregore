---
summary: How memory search ranks facts and events by keyword and meaning, and which project it searches.
tags: [egregore/oneironautics]
---
# Search and recall

`memory search "<words>"` returns matching facts and events, each with a snippet.

## Modes

| Flag | Behaviour |
|---|---|
| none | **Hybrid.** Keyword and meaning rankings are fused |
| `--meaning` | Meaning only. Fails when embeddings are unavailable |
| `--fts` | Raw FTS5 syntax over keywords only. Quote words that hold punctuation |

## Keyword ranking

The words become an FTS5 query that matches any of them. Common words such as "the" and "how" are dropped unless nothing else is left. FTS5 ranks facts and events, and the top 50 of each go forward.

## Meaning ranking

The query is embedded and compared by cosine similarity with the stored vectors. Facts are scored whole, and an event by its best chunk. The top 50 go forward. See [[Embeddings]].

## Fusion

Hybrid search merges the two rankings by reciprocal rank fusion: an item scores `1 / (60 + rank)` in each list it appears in, and the scores add. An item both rankings like beats one that only one ranks first. The first `--limit` items (10 by default) are shown.

If the embedder is unavailable, a hybrid search prints `[keyword matches only: <reason>]` and uses the keyword ranking alone.

## Scope

By default a search covers events of the current project and facts of the current project or `everywhere`. `--everywhere` covers all projects. A miss in the current project says so and suggests `--everywhere`.

## Reading what you found

Each hit names an event or fact id. `memory read <event id> --around <n>` prints the event and its neighbours in the session, and `memory read <fact id> --fact` prints a fact with its sources. A hit on a superseded fact says which fact replaced it. See [[memory CLI]].

## See also

- [[Embeddings]]
- [[Facts and pins]]
- [[Memory data model]]
- [[memory CLI]]
