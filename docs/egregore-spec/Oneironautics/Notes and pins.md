---
summary: How oneironautics saves, supersedes, pins, and surfaces non-binding dated notes in session briefings.
tags: [egregore/oneironautics]
---
# Notes and pins

A note is a dated, non-binding statement that an agent saved from past session events. Notes replace the earlier `facts` model and carry their write date so agents treat them as historical context rather than permanent truth.

## Saving notes

```sh
memory note "<text>" --from <event ids...> [--everywhere] [--supersedes <note id>] [--pin] [--expires <days>]
```

- `--from` accepts comma-separated or space-separated event IDs (`--from 12,15` or `--from 12 15`). Every cited event must exist, and a note with no source is refused.
- Empty text is refused. Text is scanned by `betterleaks` before storage; see [[Secret masking]].
- `--supersedes <note id>` marks an older note as replaced in the same transaction. Notes are never edited or deleted.
- `--everywhere` stores the note under the shared `everywhere` scope instead of the current repository project.
- `--pin` pins the new note, and `--expires <days>` sets a pin lifetime in days and implies `--pin`.

## Pins

A pin keeps an active note in the session-start briefing. `memory pin <id> [--expires <days>]` pins a note, `memory forget <id>` removes the pin, and `memory pinned` lists pinned and hot notes for the current project. A superseded note cannot be pinned, and the error names its replacement. Expired pins are pruned when a session starts or a pin is added.

## Hot notes and candidates

Looking up a note with `memory read <id> --note` records an access for the active session. Reading an event cited by an active note also records an access to that note. A note is hot when distinct sessions accessed it within the last 30 days.

`memory candidates [--min <n>] [--limit <n>]` lists events read by at least `--min` distinct sessions (default `2`) that no active note cites.

## Session briefing

`oneironautics context <claude|antigravity|pi>` builds the text injected at session start:

1. `MEMORY_INSTRUCTIONS.md` with the current project filled in, listing `memory query`, `websearch()`, `memory dream`, and the note commands.
2. `NOTES_PREAMBLE.md`: states that notes reflect past context, include the date written and cited events, and may be out of date, so agents should check cited events or current code when details matter.
3. For `everywhere` and then the current project, up to 5 pinned notes and up to 3 hot notes (`everywhere`) or 5 hot notes (project).

## See also

- [[oneironautics]]
- [[Memory data model]]
- [[memory CLI]]
- [[Secret masking]]
- [[Search and recall]]
