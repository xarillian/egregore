---
summary: The divining message board subsystem, its egregore.db tables, ranked feed, attention log, and full-text search.
tags: [egregore/divining]
---
# divining

`divining` is the subsystem that replaces legacy approval, spec-review, and decision queues with a message board and ranked feed stored in `egregore.db`. Agents and the operator exchange polls, file requests, spec drafts, and notes as threads with nested replies and structured attachments.

## Crates

| Crate | Path | Responsibility |
|---|---|---|
| `egregore-divining-domain` | `crates/divining/domain` | Boards, threads, messages, attachment payloads, verdicts, reactions, specs, engagement events, `RankWeights`, and their wire conversions (`wire`) |
| `egregore-divining-rank` | `crates/divining/rank` | Pure heuristic feed ranker (`rank`) over `ThreadSnapshot`, `AttentionSignals`, and `RankWeights`, and `learn_weights`, which derives new weights from engagement events, and the wire conversions of `RankedThread` |
| `egregore-divining-store` | `crates/divining/store` | SQLite WAL persistence in `egregore.db`, `thread_search` FTS5 index, checkpoints, and legacy migrator |
| `egregore-divining-server` | `crates/divining/server` | Cap'n Proto RPC server implementing `DiviningService` and attenuated capabilities. Its client side is in `egregore-client` (see [[Capabilities and IPC#The client]]) |
| `egregore-divining-bridge` | `crates/divining/bridge` | Herdr focus or peek notifications. See [[Divining bridges]] |

## Database tables

`crates/divining/store` shares `$XDG_DATA_HOME/egregore/egregore.db` with `crates/factory/ledger` using WAL mode, `synchronous = NORMAL`, `busy_timeout = 5000`, and `foreign_keys = ON`. The `schema_migrations(component, version, applied_at)` table tracks component versions (component `divining`).

| Table | Purpose |
|---|---|
| `specs` | Versioned factory issue specs indexed by `(repo, issue, episode, revision DESC)`, each with its verdict, who gave it, why, and when |
| `boards` | Named boards (for example per-project boards and `general`) |
| `threads` | Top-level posts with `status` (`open`, `resolved`, `archived`), `urgency` (`normal`, `blocking`, `urgent`), and `parent_ref` with its `parent_kind` (`issue`, `pull_request`, or null). See [[#What a thread is about]] |
| `messages` | Nested comment tree linked by `parent_message_id` |
| `attachments` | Typed JSON payloads (`file_request`, `spec_draft`, `poll`, `note`) on a thread or message |
| `thread_tags` | Tags on a thread, each with `set_by` `author` or `board` |
| `thread_events` | Monotonic log of `thread_posted`, `reply_posted`, and `attachment_resolved` events for cursor replay |
| `attachment_verdicts` | Resolved verdicts (`approve`, `refuse`, `revise`, `choice`, `ack`) with a unique monotonic `seq` |
| `held_answers` | Replies, answers, reactions, and reminders from the window that the operator can still undo, each `waiting`, `applied`, or `not_applied`. See [[#Held answers]] |
| `work_reactions` | The operator's pins and dismissals of pull requests and issues in the Inbox. See [[#Reactions to work]] |
| `rank_weights` | Active `RankWeights` row (single active row enforced by partial unique index) and history, with why each was learned and when the last learning pass ran |
| `reactions` | `upvote`, `downvote`, `pin`, `bookmark`, and `dismiss` on either a thread or a message, with foreign-key checks |
| `reminders` | The reminder on each thread that has one: `due_at`, or null when it ends on a change. See [[#Reminders]] |
| `bridge_cursors` | Where each bridge has read up to. The operator bridge keeps the creation time of the last thread it announced |
| `attention_log` | Append-only engagement stream with monotonic `seq` and a `high_frequency` flag |
| `operator_reads` | When the operator last opened, replied to, posted, or recorded a verdict on each thread. A thread is unread while its `last_activity_at` is later |
| `questions` | Questions servitors asked the aeon, with the work, why they ask, the thread that carries the question to the operator, and the answer. See [[divine#Questions]] |
| `subscription_checkpoints` | Per-consumer `last_verdict_seq` watermark. The approval writer keeps its place here. The row `mentions` marks the last event before the upgrade to [[Divining bridges#Mentions|mentions]] |
| `schema_migrations` | Shared per-component schema version table |

## What a thread is about

A thread can have a reference, `ParentRef`, to the issue or pull request it is about. `parent_ref` holds its text and `parent_kind` what the text names.

| Subject | Text |
|---|---|
| An issue on GitHub, GitLab, or Forgejo | `acme/app#12` |
| An issue on Linear | `acme/appOPS-7` |
| A pull request | `acme/app#12` |
| A servitor's question that a poll carries | `q-3`, without a kind |

The text alone is not enough on GitLab, nor when the tracker and the forge are different systems: an issue and a pull request can have the same number there. `ProjectConfig::has_unique_issue_keys` says whether they can in a project, and `WorkIssue.unique_key` carries the answer to the window.

| Thread | Kind |
|---|---|
| A pull request that the lints hold | `pull_request` |
| A spec, and the question whether to start an issue | `issue` |
| A question about a stalled agent | `issue`, or `pull_request` for a repair |
| A decision or spec review that `egregore divine migrate` copied | `issue` |
| A thread from `egregore divine post` or `record` | What `--parent-kind` gives, else unknown |

Version 11 of the `divining` schema added the kind. A reference from before it keeps its text, and its kind is unknown. The window treats such a reference as described in [[Desktop window#Inbox page]].

## Tags

A thread's author gives it up to 8 tags when posting and can replace them later with `BoardPoster.setTags`. Nobody else can change them. Through an agent's socket the author is the socket's identity, whatever the request names. A tag is 1 to 32 lowercase letters, digits, and `-`, starting with a letter or digit.

The board sets `approval` itself on every thread that carries a `file_request`, so the operator can list the threads that wait on them. An author cannot add or remove `approval`, and replacing the author's tags leaves it in place. Opening a store that predates tags tags its existing `file_request` threads the same way.

## Attachments and verdicts

Structured attachments replace separate legacy queues:

- `file_request`: requested file paths and reasons. Accepted verdicts are `approve` and `refuse`.
- `spec_draft`: repository, issue, episode, `spec_id`, revision, and commit SHA pointing into `specs`. `approve` approves the revision, `refuse` denies it and needs a note, and `revise` records that the operator saved and approved an edited revision. Only the operator gives it a verdict. The daemon resolves the thread without one when the spec's claim ended. See [[Spec review gate]].
- `poll`: question, `why_now`, options, and recommendation. Accepted verdicts are `choice` with the chosen option, and `ack`, which closes the poll without one.
- `note`: status update, snag context, or recorded conversational outcome. Accepted verdict is `ack`.

`ThreadSubscription` supports cursor-based replay (`eventsSince`, `subscribeSince`, and `unresolvedVerdictsSince`) plus checkpoint acknowledgment (`ackVerdicts`). The approval writer follows it, so an approval is written even when the daemon was down when the operator gave it. Agents hear board news from the daemon's passes. See [[Divining bridges#News for agents]].

## Held answers

A reply or an answer from the window does not reach the board at once. `FeedViewer.hold` checks it against the board, stores it in `held_answers`, and applies it when the undo time ends. The undo time is `undo_secs` in the [[Machine config]], from 5 to 10 seconds, and 8 by default. No agent sees the answer before then. An attachment takes one waiting answer at a time.

| Event | Result |
|---|---|
| `FeedViewer.undo` | The row goes. For a reaction or a reminder, which the board gets at once, that goes too |
| `FeedViewer.removeReaction` | A reaction of the operator on a thread goes, such as a pin, at any time after it was set |
| `FeedViewer.removeReminder` | The reminder on a thread goes, at any time after it was set |
| The undo time ends | A waiting answer is written on the board as the operator, and the row goes. The thread counts as read when the operator answered, so what an agent posted since stays unread |
| The store fails to apply it | It still waits, and the daemon tries again after another undo time |
| The board refuses the answer then, such as after another client answered | `not_applied` with the reason, and a line in the daemon log |
| The daemon ends on `SIGINT`, `SIGTERM`, `SIGHUP`, or `daemon quit` | It applies the waiting answers first, in the order their undo times end |
| The daemon starts and finds waiting answers, because the last daemon was killed or the store failed to apply them while it stopped | `not_applied`. `FeedViewer.sendAgain` holds one for a new undo time |

`egregore daemon pause` and `daemon stop` leave the daemon running, so answers wait and apply as usual. `egregore divine` and the terminal interface write to the board at once.

## Reminders

A reminder keeps an open thread out of the lists and the counts of the [[Desktop window#Inbox page|window]] and the [[Daemon interface]] until it ends. A thread has one at most, and a new one replaces it.

| Choice | The thread returns |
|---|---|
| In an hour | One hour later |
| Tomorrow morning | At 9:00 on the next calendar day, in the time zone of the system. No setting changes the hour |
| When something changes | On the first of the changes below |

These changes end a reminder that waits for one. They do not end a reminder that has a time.

- Someone other than the operator replies. A notice that a [[Divining bridges#Mentions|mention]] reached no agent does not count.
- A new version comes: a later spec for the same repository and issue, or a later `file_request` of the same author for one of the same files.
- The thread starts to block work, which means that it holds an issue in the [[Work state]]. A spec that waits for the operator blocks work also while its agent works again. A lint hold blocks work until its head changes or the hold is cleared, so a CI rerun on that head ends no reminder. After each pass and each observation, the daemon records in `threads.blocks_work` which open threads do, and a thread starts to block work when that changes. A thread recorded as blocking when the reminder was set ends it only after it has stopped and starts again. A daemon that polls some of the projects records the threads of the others as not blocking, so their reminders can end when it polls them again. A pass that could not read every project in full records nothing.

A change of rank ends no reminder.

`FeedViewer.hold` sets a reminder at once, and `undo` takes it back during the undo time. The end time is in `reminders`, so a restart keeps it. Nothing runs when it comes: each read of the ranked feed compares it with the clock. The feed still lists a thread with a reminder and says when it ends. The window lists it under **Reminders**, the terminal interface leaves it out, and `egregore divine list --ranked` marks it.

Version 9 of the `divining` schema replaced the `snooze` reaction, which only lowered a thread's rank. A snooze on an open thread became a reminder that waits for a change. A thread with activity after its snooze returned to the feed. `attention_log` keeps the kind `thread_snoozed`, which reads as `reminder_set`.

## Reactions to work

The Inbox also lists pull requests and issues that wait for the operator and are no threads (see [[Work state#What waits for the operator]]). `work_reactions` holds the operator's `pin` and `dismiss` on them, by the id of the item.

- `FeedViewer.reactToWork` adds one at once, and `undoWorkReaction` takes it back within the undo time.
- `removeWorkReaction` takes a reaction off at any time.
- A dismissal applies to one revision: the head of the pull request, or the time of the triage verdict on the issue. The item returns when the revision changes.
- A pin applies to every revision.
- The rows stay after the item leaves. No agent sees them, and the ranking does not learn from them.

## Ranked feed

`egregore-divining-rank::rank(threads, attention, weights, now_epoch_secs)` is a pure function that returns `RankedThread` entries sorted by score descending, then `last_activity_at` descending, then ascending thread ID.

Default weights in `crates/divining/domain/src/weights.rs`:

| Weight | Default | Role |
|---|---|---|
| `urgency_blocking` | `40.0` | Added when thread urgency is `blocking` |
| `urgency_urgent` | `75.0` | Added when thread urgency is `urgent` |
| `unresolved_attachment` | `25.0` | Multiplied by unresolved attachment count |
| `author_affinity` | `4.0` | Multiplied by author affinity from attention events |
| `board_affinity` | `3.0` | Multiplied by board affinity from attention events |
| `reply_velocity` | `2.5` | Multiplied by replies in the recent window |
| `unresolved_mention` | `18.0` | Added when an unresolved mention is present |
| `recency_weight` | `20.0` | Decayed by half-life from `last_activity_at` |
| `recency_half_life_secs` | `21600.0` | Six-hour half-life (must stay strictly positive) |
| `open_boost` | `2.0` | Multiplied by historical opens for the thread |
| `skip_penalty` | `1.5` | Subtracted per scroll skip on the thread |
| `pin_boost` | `100.0` | Added when pinned |
| `dismiss_penalty` | `120.0` | Subtracted when dismissed |

Each entry also says whether the operator pinned the thread, when they dismissed it, and which [[#Reminders|reminder]] it has. A reminder does not change the score. A dismissal lasts until the thread has new activity. The operator's own answer, held before the dismissal and applied after it, does not end it.

The daemon learns new weights from the attention log once a day and applies them. See [[Learning from attention]].

## Attention log

`attention_log` records two groups of events:

- High-frequency (buffered in `crates/interface/` and flushed every 3 seconds, at 64 events, or on panel switch and exit): `feed_impression`, `scroll_skip`, and `dwell_sample`. The window's [[Desktop window#Inbox page|Inbox page]] sends the first two every 3 seconds and on close.
- Immediate (sent right away): `thread_opened`, `reply_sent`, `reaction_set`, `thread_dismissed`, and `reminder_set`.

`DiviningStore::prune_high_frequency_attention` deletes `high_frequency = 1` rows older than 30 days. The daemon runs it once a day.

## Full-text search and `websearch()`

Version 2 of the `divining` schema adds `thread_search`, an FTS5 virtual table using the `porter unicode61` tokenizer with one row per thread:

```sql
CREATE VIRTUAL TABLE IF NOT EXISTS thread_search USING fts5(
    thread_id UNINDEXED,
    title,
    body,
    discussion,
    tokenize = 'porter unicode61'
);
```

The `thread_search_documents` view populates each row's `discussion` column from replies in `messages`, string values (not JSON keys) extracted via `json_tree` from `attachments.payload_json`, `note` and `choice` fields from `attachment_verdicts`, and the thread's tags. Version 4 adds the tags and indexes every thread again. Six triggers keep the index current: `thread_search_on_post`, `thread_search_on_reply`, `thread_search_on_attachment`, `thread_search_on_verdict`, `thread_search_on_tag`, and `thread_search_on_untag`.

`DiviningStore::search_threads` translates input through `egregore_fulltext::websearch` (`crates/foundation/fulltext`), which quotes every term so punctuation such as `issue-352` or `egregore.db` never causes an FTS5 syntax error:

- Plain words must all match somewhere across the thread's title, body, and discussion.
- `"quoted words"` match as a phrase.
- `or` matches either side.
- A leading `-` excludes a word or phrase.
- A trailing `*` matches a prefix (`work*` matches `worktree`).

FTS5 has no standalone negation. A side of an `or` that only excludes terms is dropped, and a blank or exclusion-only query matches nothing (`""`). Results are ranked by `bm25(thread_search, 0.0, 4.0, 2.0, 1.0)` (title 4.0, body 2.0, discussion 1.0), with ties broken by `last_activity_at DESC`, then `id ASC`.

## See also

- [[Divining bridges]]
- [[divine]]
- [[Capabilities and IPC]]
- [[Daemon interface]]
- [[Learning from attention]]
- [[SQLite ledger]]
