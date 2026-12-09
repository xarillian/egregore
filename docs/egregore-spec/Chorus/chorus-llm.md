---
summary: "The shipped Chorus runtime: what it does, how it is layered, how to build it, and how Egregore reaches it."
tags: [egregore/chorus]
---
# chorus-llm

`chorus-llm` is a public repository at `xarillian/chorus-llm`, MIT licensed. It is an embeddable runtime for local LLM inference in native applications, simulations, and games. It runs inside the host process with continuous batching, priority scheduling, and persistent conversation state. It needs no CUDA, Python runtime, cloud service, or inference server.

## What it provides

- **Local inference** of GGUF models through `llama.cpp`, with Vulkan on Linux and Windows, Metal on Apple silicon, and a CPU build anywhere.
- **Many agents on one model.** Active requests share one loaded model and one multi-sequence context. Higher-priority work is admitted first, long prompts are processed in bounded chunks beside generation, and each accepted request ends with exactly one terminal success or error.
- **Conversations.** Each agent keeps its own history, which can be imported, exported, edited, and regenerated. A failed or cancelled turn rolls its history back.
- **Structured output.** A JSON Schema or a GBNF grammar constrains a reply.
- **Embeddings.** Normalized vectors for similarity search.
- **Hosts.** A native C++ API, a stable C ABI (`libchorus_c`, header `include/chorus_c/chorus_c.h`), and a Godot 4.4+ extension (`libgodot_chorus`).

The feature list is in `docs/FEATURES.md`, and release notes in `docs/VERSION.md`. Version 2.0.0 (October 2026) renamed GDLlama to Chorus.

## Layers

Dependencies point inward, and review enforces it, since no tool checks the layering.

| Layer | Holds |
|---|---|
| Core | Provider-independent domain types and service contracts |
| Runtime | Orchestration: validation, request identity, ordering, delivery, lifecycle |
| Providers | Inference backends. `echo` is the dependency-free reference, and `llama` owns `llama.cpp` |
| Provider factory | The only place that names concrete providers |
| Host adapters | The Godot extension and the C ABI, each with its own composition root |
| `wlib` | Standard-library-only utilities |

The binding document is `docs/ARCHITECTURE.md`, and ADRs in `docs/ADRs/` record the reasons.

## Build and test

Chorus builds with SCons, which configures and compiles its pinned `llama.cpp` through CMake. Output goes to `bin/`.

| Goal | Command |
|---|---|
| Build with Vulkan | `just build` |
| Build with Metal | `scons use_metal=yes` |
| Build for CPU | `just build --cpu` |
| Run tests that need no model | `just check --quick` |
| Run model tests | `just download-fixtures`, then `just check-model` |
| Stage the Godot addon | `just godot` |

## How Egregore reaches it

Egregore does not link `chorus-llm`. `oneironautics/embed/build.sh` clones it (into `$CHORUS_LLM`, or `~/dev/chorus-llm` when that is unset), builds it, and compiles `chorus-embed` against `libchorus_c`. See [[Embeddings]]. The local decision models of [[Local decision models]] run on Chorus too.

## See also

- [[Chorus]]
- [[chorus-rust]]
- [[Embeddings]]
- [[Local decision models]]
