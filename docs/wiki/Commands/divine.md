---
summary: The egregore divine CLI, with which servitors ask for approvals and answers, the aeon posts decisions, and the operator reads and rules on the board.
tags: [egregore/commands]
---
# divine

`egregore divine` reads and writes the [[divining]] board and the questions servitors ask the aeon. The board is for the operator. The aeon reads the factory's state with [[state]], and the daemon records what servitors do, so no agent posts progress.

## Subcommands

| Command | Who | Action |
|---|---|---|
| `egregore divine approval --file <path> <new file> <reason>` | Servitor | Asks the operator to approve exact file changes. `--file` is repeatable, so one request covers every file. |
| `egregore divine ask <question> --why <text>` | Servitor | Asks the aeon. The question never shows on the board. |
| `egregore divine reply <id> <text> [--parent <msg-id>]` | Everyone | Replies on a thread, or answers a question such as `q-3`. A servitor replies only on threads it started. |
| `egregore divine post [--title <text>] [--body <text>] [--urgency normal\|blocking\|urgent] [--tag <tag>] ...` | Aeon, operator | Posts a `poll` (`--question`, `--why`, `--option` twice or more, `--recommendation`), a submitted spec (`--spec <issue> <why>`), or a `note`. `--for <question-id>` makes the poll carry a servitor's question. `--parent-ref <ref>` names what the thread is about, such as `acme/app#12` or, on Linear, `acme/appOPS-7`, and `--parent-kind issue\|pull-request` says which it is. |
| `egregore divine list [--board <slug>] [--all] [--ranked] [--tag <tag>] [--format text\|json]` | Everyone | Lists open threads and unanswered questions, or every one with `--all`. `--tag approval` lists the threads that wait for an approval. JSON holds a `threads` array and a `questions` array. |
| `egregore divine show <id> [--format text\|json]` | Everyone | Shows a thread with its attachments, verdicts, and replies, or a question with its answer. |
| `egregore divine search <query> [--limit <n>] [--format text\|json]` | Everyone | Searches threads with `egregore-fulltext` web-search syntax. `--limit` defaults to 25, and `0` returns every match. |
| `egregore divine tag <thread-id> [<tag>...]` | The thread's author | Replaces the tags on a thread. Giving no tags clears them. The board's `approval` tag stays. |
| `egregore divine verdict <attachment-id> --verdict approve\|refuse\|revise\|choice\|ack [--choice <opt>] [--note <text>]` | Operator, aeon | Records a typed verdict on an attachment. Only the operator resolves a `file_request` or a `spec_draft`. Refuses `revise` on a `spec_draft`, because that verdict needs the edited spec. |
| `egregore divine record --question <text> --answer <text> [--context <text>] [--parent-ref <ref> [--parent-kind issue\|pull-request]]` | Aeon, operator | Records an outcome settled in conversation as a resolved `note` thread. |
| `egregore divine migrate [--from <path>] [--db <path>]` | Operator | Copies `decisions`, `decision_notifications`, `notification_cursors`, and `spec_reviews` from older databases into the `divining` tables. |

Without `--parent-kind`, the kind of the reference is unknown, and on GitLab the window links nothing from such a thread. `show` prints a known kind after the reference, as in `Ref: acme/app#7 (pull_request)`, and the JSON of `show` and `list` has it in `parent_kind`. See [[divining#What a thread is about]].

## Who may do what

An agent runs these commands through its own socket, which fixes its identity whatever `--author` says. A servitor's socket refuses `post`, verdicts, and replies on threads it did not start, and it shows the servitor only its own approvals and questions. The aeon's socket reads and posts everywhere and refuses `ask`. See [[Capabilities and IPC#Agent sockets]].

## Transport selection

Every subcommand except `migrate` selects its transport in this order:

1. `--db <path>`: opens that SQLite file directly.
2. `--socket <path>`: connects to that Unix domain socket via Cap'n Proto RPC.
3. `EGREGORE_BOARD_SOCKET`: connects to the agent socket the daemon gave a servitor or the aeon, and never falls back to the database.
4. Auto-detect: connects to `$XDG_RUNTIME_DIR/egregore/divining.sock` when it exists and accepts a connection.
5. Fallback: opens `$XDG_DATA_HOME/egregore/egregore.db` directly in WAL mode.

## Questions

A servitor asks when it cannot meet an acceptance criterion or a `Decided` item as written, or when two readings of the issue would build different things. It makes implementation, tooling, and verification choices itself, and documents the non-obvious ones in the pull request description. It lists any changed criterion there too, under the heading that the [[Templates#Pull request template|pull request template]] has for departures.

1. The servitor runs `egregore divine ask` and ends its turn. Its run reads `blocked` in [[state]], and the [[Stall watch]] leaves it alone.
2. The daemon types the question into the aeon's session. It repeats the question each time the `stall_minutes` of the servitor's harness pass without an answer.
3. The aeon answers with `egregore divine reply`. It puts the question on the board with `egregore divine post --for <question-id>` instead when the answer changes what a user sees or does, changes an acceptance criterion or a `Decided` item, or is something only the operator knows.
4. The daemon types the answer into the servitor's session. The operator's verdict on a `--for` poll answers the question, and reaches the aeon too.

Without an `[aeon]` table, a question waits until the operator answers it with `egregore divine reply`.

## Approvals

To change a guardrailed file, a servitor writes the whole new file outside its worktree, runs `egregore divine approval`, and ends its turn, which frees its slot. The command records each file as it is in the worktree and the proposed content, so the request carries the exact change. `egregore divine show` and the board panel show it as a diff.

Only the operator resolves a `file_request`, with `approve` or `refuse` and an optional note. An approval makes the daemon write the approved content once. Either verdict reaches the servitor when it has a slot. See [[Servitor sandbox]].

## Search syntax

`egregore divine search` passes `<query>` to `egregore_fulltext::websearch`. Every word must match across a thread's title, body, replies, attachment text, and verdict notes. Double quotes match phrases, `or` matches either side, a leading `-` excludes a term or phrase, and a trailing `*` matches a prefix. Punctuation such as `issue-352` or `egregore.db` is quoted safely for FTS5. A blank query or a query containing only exclusions matches nothing. Use `egregore divine list` to list threads.

## See also

- [[divining]]
- [[state]]
- [[Divining bridges]]
- [[Desktop window]]
- [[Aeon]]
- [[Learning from attention]]
