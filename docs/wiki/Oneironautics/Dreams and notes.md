---
summary: How a dream covers past sessions and writes the only notes in memory.db.
tags: [egregore/oneironautics]
---
# Dreams and notes

A **dream** is one pass over the sessions that no earlier dream covered. Notes come only from dreams, and each note cites the events that it rests on. What a note should say, and what starts a dream, are not decided yet (#479).

## Running a dream

```sh
memory dream start
memory dream note "<text>" --from <event ids...>
memory dream end
```

- `start` opens a dream and lists the sessions to cover, oldest first. It leaves out the dreamer's own session and any session still logging after the dream started. Only one dream can be open.
- `note` needs an open dream, some text, and at least one existing event. `--from` accepts comma-separated or space-separated event IDs. The text is masked first. See [[Secret masking]].
- `end` closes the dream and records the sessions that it covered. A session that logged more events in the meantime stays uncovered, so the next dream sees all of it.

A dream that is never ended covers nothing, so its sessions come back in the next one.

## Reading notes

```sh
memory query "SELECT n.note, s.event_id FROM notes n JOIN note_sources s ON s.note_id = n.id"
```

A starting session is not shown any notes. It receives only the instructions for searching the log. See [[Searching the log]].

The board attention cycle in [[Dreaming and salience]] shares the word but writes no notes.

## See also

- [[oneironautics]]
- [[Memory data model]]
- [[memory CLI]]
- [[Secret masking]]
