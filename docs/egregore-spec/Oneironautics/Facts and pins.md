---
summary: How facts are recorded, superseded, pinned, and ranked hot, and what a new session is told.
tags: [egregore/oneironautics]
---
# Facts and pins

A fact is one durable statement that an agent distilled from past sessions. Facts are what a new session reads first.

## Recording

```sh
memory record "<fact>" --from <event ids> [--everywhere] [--supersedes <fact id>] [--pin] [--expires <days>]
```

- The text must not be empty, and every cited event must exist. A fact with no source is refused.
- The fact is masked, then stored in one transaction with its sources.
- `--supersedes` marks an older fact as replaced. The old fact must exist and must not already be replaced. Facts are never edited or deleted, so history stays readable.
- `--everywhere` stores the fact for every project instead of the current one.
- `--pin` pins the new fact, and `--expires` sets a pin lifetime in days and implies `--pin`.

## Pins

A pin keeps a fact in every new session's briefing. `memory pin <id> [--expires <days>]` pins an active fact, `memory forget <id>` removes the pin, and `memory pinned` lists what a new session would see. A superseded fact cannot be pinned, and the error names its replacement. Expired pins are removed when a session starts or a pin is added.

## Hot facts

Looking up a fact counts as an access by the session that did it. Reading an event that a fact cites counts as an access to that fact, and so does recording a fact from events other sessions read. A fact is **hot** when distinct sessions accessed it in the last 30 days. Hot facts that are not pinned appear in the briefing, labelled with the number of sessions.

`memory candidates` is the opposite view: events that at least `--min` sessions read (2 by default) and that no active fact cites. They are the best material for new facts. `memory read` prints the same hint when a session reads such an event.

## The session briefing

`oneironautics context` builds the text a starting session receives:

1. Usage instructions for `memory`, with the current project filled in.
2. For `everywhere` and then the current project: up to 5 pinned facts, and up to 3 hot facts for `everywhere` or 5 for the project.

Each fact line shows its id, whether it is pinned or looked up, and the events it cites, so an agent can check a fact against its source.

## See also

- [[Memory data model]]
- [[Search and recall]]
- [[memory CLI]]
- [[Secret masking]]
