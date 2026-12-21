---
summary: The Chorus family of local inference projects, and where Egregore uses them.
tags: [egregore/chorus]
---
# Chorus

Chorus is the maintainer's local inference runtime. It runs GGUF models inside the host process, so an application needs no cloud service or separate inference server. One loaded model serves many independent agents at once. Egregore reaches it through `chorus-decide` for local decision models.

## Projects

| Project | What it is |
|---|---|
| [[chorus-llm]] | The shipped runtime, written in C++ with a C ABI and a Godot extension. It is the master repository |
| [[chorus-rust]] | The rewrite in Rust. It will merge into `chorus-llm` and ship under its name |
| GDLlama | The predecessor: a Godot node that drove `llama.cpp` directly, one generation per node. It could not grow batching, so Chorus replaced it (ADR-000 in `chorus-rust`) |
| `chorus-decide` | The command Egregore runs for a local decision model |

## Where Egregore uses Chorus

- **Local decision models.** A project that sets `backend = "local"` runs triage on a GGUF model on this machine. Egregore starts one `chorus-decide` process per request, and the model runs on Chorus. See [[Local decision models]].
- **A managed project.** `chorus-rust` is itself an Egregore project, with a `Triage` environment holding `TYPESAFE_API_KEY`. It is private on a plan that cannot require status checks, so Egregore's merge rule cannot apply there. See [[Merge rule]].

## See also

- [[chorus-llm]]
- [[chorus-rust]]
- [[Local decision models]]
- [[External systems]]
