---
summary: How memory computes and stores embeddings with chorus-embed so search can match by meaning.
tags: [egregore/oneironautics]
---
# Embeddings

Embeddings are optional. Without them, hybrid search falls back to keywords and `--meaning` fails with a message that names the missing piece.

## Parts

| Part | Role |
|---|---|
| `chorus-embed` | A small C program built against [[chorus-llm]]. It reads NUL-separated texts on stdin and writes one record per text: a 32-bit dimension, then that many 32-bit floats. A text the model rejects gets dimension 0 |
| `embeddinggemma-2-Q8_0.gguf` | The embedding model, stored in `~/.cache/agents/models` |
| `oneironautics/embed/build.sh` | Clones and builds `chorus-llm` if needed, builds `chorus-embed`, and fetches the model |

## What is embedded

- Events of kind `user`, `assistant`, and `thinking`, in chunks of 2,000 characters. Tool calls and results are not embedded.
- Facts, whole.

Documents and queries get the model's own prefixes, so the two sit in one space.

## When

Embedding is lazy. A search first embeds every event and fact that has no vector for the current model, and then ranks. Switching the model file deletes vectors made by other models. Each vector is stored as a blob in `event_vectors` or `fact_vectors`.

## Finding the binary

`ONEIRONAUTICS_EMBED_BIN`, then `$EGREGORE_DIR/oneironautics/embed/chorus-embed`, then `~/dev/projects/egregore/oneironautics/embed/chorus-embed`, then the legacy `~/.agents/memory/embed/chorus-embed`.

## See also

- [[Chorus]]
- [[Search and recall]]
- [[Memory setup]]
- [[Local decision models]]
