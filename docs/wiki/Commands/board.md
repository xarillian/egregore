---
summary: The egregore board CLI for posting, reading, replying, resolving verdicts, searching, migrating, and reviewing rank weight proposals.
tags: [egregore/commands]
---
# board

`egregore board` replaces the retired `egregore decision` command group. It talks to the `divining` pillar over `divining.sock` when a daemon is running, or falls back directly to `egregore.db` in SQLite WAL mode.

## Subcommands

| Command | Action |
|---|---|
| `egregore board post [--board <slug>] [--title <text>] [--body <text>] [--urgency normal\|blocking\|urgent] ...` | Posts a thread with an optional `poll` (`--question`, `--why`, `--option` twice or more, `--recommendation`), `file_request` (`--file <path> <new file> <reason>` repeatable), `spec_draft` (`--spec-path`, `--issue`, `--episode`, `--commit-sha`), or `note` (`--context` or `--body`). `--tag <tag>` (repeatable) tags the thread. |
| `egregore board list [--board <slug>] [--all] [--ranked] [--tag <tag>] [--format text\|json]` | Lists open threads, or all threads with `--all`. `--ranked` sorts using the `egregore-divining-rank` heuristic ranker. `--tag` keeps only threads with that tag, so `--tag approval` lists the threads that wait on the operator. |
| `egregore board tag <thread-id> [<tag>...] [--author <id>]` | Replaces the tags you gave a thread you started. Giving no tags clears them. The board's `approval` tag stays. |
| `egregore board show <thread-id> [--format text\|json]` | Shows a thread, its attachments, verdicts, and nested replies. |
| `egregore board reply <thread-id> <body> [--parent <msg-id>] [--author <id>] [--role <role>]` | Appends a reply to a thread or parent message. |
| `egregore board verdict <attachment-id> --verdict approve\|refuse\|revise\|choice\|ack [--choice <opt>] [--note <text>]` | Records a typed verdict on an attachment with a monotonic `seq`. |
| `egregore board record --question <text> --answer <text> [--board <slug>] [--context <text>] [--parent-ref <ref>]` | Records an already-settled conversational outcome as a resolved `note` thread with an `ack` verdict. |
| `egregore board search <query> [--limit <n>] [--format text\|json]` | Searches threads with `egregore-fulltext` web-search syntax. Accepts queries starting with `-`. Default `--limit` is 25 (`0` returns every match). |
| `egregore board migrate [--from <path>] [--db <path>]` | One-shot migrator copying legacy `decisions`, `decision_notifications`, `notification_cursors`, and `spec_reviews` into `divining` tables. |
| `egregore board proposals list [--pending] [--format text\|json]` | Lists `RankWeights` proposals that the daemon learned from the operator's attention. |
| `egregore board proposals approve <id>` | Approves a pending proposal and activates its weights atomically in `rank_weights`. |
| `egregore board proposals reject <id>` | Rejects a pending proposal without changing active weights. |

## Transport selection

Every subcommand except `migrate` selects its transport in this order:

1. `--db <path>`: opens that SQLite file directly.
2. `--socket <path>`: connects to that Unix domain socket via Cap'n Proto RPC.
3. `EGREGORE_BOARD_SOCKET`: connects to the agent socket the daemon gave a servitor or the aeon, and never falls back to the database. Every command works through it except verdicts from a servitor, and posts carry the socket's identity whatever `--author` says.
4. Auto-detect: connects to `$XDG_RUNTIME_DIR/egregore/divining.sock` when it exists and accepts a connection.
5. Fallback: opens `$XDG_DATA_HOME/egregore/egregore.db` directly in WAL mode.

## When agents post to the board

Agents post a `poll` when they need to change or drop an acceptance criterion or a `Decided` item, or when the issue and specification contain a genuine product or behavioral ambiguity. A change departs from an acceptance criterion when the operator, reading only the acceptance criteria and the `Decided` section, would be surprised by what the software does. Agents list any answered change under `## Differences from the issue`.

Agents make implementation, tooling, and verification choices themselves and document non-obvious choices in the pull request description. They never post to ask about behavior that no criterion requires.

To change a guardrailed file, an agent writes the whole new file outside its worktree and posts a `file_request` with one `--file <path> <new file> <reason>` per file. The command records each file as it is in the worktree and the proposed content, so the request carries the exact change. `egregore board show` and the board panel show it as a diff. Only the operator resolves a `file_request`, with `approve` or `refuse` and an optional note. An approval makes the daemon write the approved content once. See [[Servitor sandbox]].

## Search syntax

`egregore board search` passes `<query>` to `egregore_fulltext::websearch`. Every word must match across a thread's title, body, replies, attachment text, and verdict notes. Double quotes match phrases, `or` matches either side, a leading `-` excludes a term or phrase, and a trailing `*` matches a prefix. Punctuation such as `issue-352` or `egregore.db` is quoted safely for FTS5. A blank query or a query containing only exclusions matches nothing; use `egregore board list` to list threads.

## See also

- [[divining]]
- [[Divining bridges]]
- [[Daemon interface]]
- [[Aeon]]
- [[Learning from attention]]
