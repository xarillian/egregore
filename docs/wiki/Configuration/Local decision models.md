---
summary: Running triage on a machine-local decision model instead of Jev, and how a classifier is chosen.
tags: [egregore/configuration]
---
# Local decision models

A machine can run triage with a decision model of its own instead of [[Jev]], TypeSafe's hosted classifier. The models run on [[Chorus]], the maintainer's local inference runtime. The models live in the optional `[decision]` table of `~/.config/egregore/config.toml`, so they never reach CI or another machine. Without that table nothing changes.

```toml
[decision]
default = "t-decision" # optional: "jev" or a name under [decision.models]

[decision.models.t-decision]
path = "/Users/me/models/T-Decision-1-4B-SystemOne-Q4_K_M.gguf" # required, absolute
command = ["chorus-decide"]                                      # optional, defaults to ["chorus-decide"]
```

A `--context-size N` in `command` sets the model's context window in tokens. Without one it uses `chorus-decide`'s default of 4096. A `--context-size` without a positive whole number after it is a configuration error.

The name `jev` is reserved for Jev, so no local model may take it. A triage run picks its classifier in this order:

1. `--decision-model <name>` on `egregore triage issue` or `egregore triage review`.
2. The manifest's `[classifier]`, when it names a `backend`.
3. The `backend` of the machine's `[defaults.classifier]`, when the run applies [[Machine config#Defaults for every project|defaults]].
4. The machine's `[decision].default`.
5. The manifest's `[classifier]` defaults, which mean Jev.

A name that is neither `jev` nor a configured model is a configuration error that lists the known names. CI has no machine config, so it always runs the manifest's classifier.

Review triage in CI or by hand applies no defaults, so a project there whose code must not reach Jev names `backend = "local"` in its own manifest. A `backend` in `[defaults.classifier]` changes issue triage, lints run on this machine, and [[triage review#In the daemon|review triage in the daemon]], and leaves `egregore triage review` as it was.

A project whose code must never reach Jev sets `backend = "local"`. Triage then runs `--decision-model <name>` when it names a model under `[decision.models]`, and otherwise the machine's `[decision].default`. A missing `[decision]` table, a missing default, a default of `jev`, `--decision-model jev`, or an unknown name is a configuration error, and triage never falls back to Jev. CI has no machine config, so triage of a local project fails there. Such a project runs review triage in the daemon. A local project needs no `TYPESAFE_API_KEY`, and `egregore diagnose` fails its `local-backend` check unless the machine's default names a local model.

For each request Egregore runs `<command...> <path>`, writes the request as one JSON line to stdin, and closes stdin. `chorus-decide` loads the model, answers with one line, either `{"answers": {...}, "usage": {...}}` or `{"error": {"code": "...", "message": "..."}}`, and exits 0. A model that fails to load exits non-zero with the reason on stderr. An error line, a non-zero exit, output that is not a decision line, or a run longer than 300 seconds fails triage with a message naming the model. Triage feedback names the local model, and the review check reports it as `chorus:<name>`.

Each `chorus-decide` process loads a whole model, so Egregore runs one at a time on a machine, across every Egregore process:

- **Queue:** a request waits for its turn in a queue of lock files in `$XDG_STATE_HOME/egregore/decision-queue` (`~/.local/state/egregore/decision-queue` without `XDG_STATE_HOME`). Requests run in the order they asked, and the wait has no limit. The 300-second limit counts only from the request's turn. The operating system releases the turn of a process that dies, so a crashed caller never blocks the queue.
- **Context check:** before it queues, Egregore estimates the request's size at one token per three bytes of its JSON line, which errs high for the source diffs lints judge. A request estimated over the model's context window fails with a message naming both sizes, and no model starts.

## See also

- [[Chorus]]
- [[Jev]]
- [[Project manifest]]
- [[Decision-model lints]]
- [[triage issue]]
- [[triage review]]
