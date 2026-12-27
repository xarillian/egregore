---
summary: How divining turns what the operator opens, answers, skips, and dismisses into proposed feed weights.
tags: [egregore/divining]
---
# Learning from attention

`divining` learns feed weights from its own `attention_log` and proposes them to the operator. Nothing changes in the feed until the operator approves a proposal.

## When it runs

While the daemon runs, it calls `DiviningStore::learn_from_attention` every 300 seconds. A pass proposes nothing when no event has arrived since the last proposal, or when the events suggest no change.

One pass reads the newest 2,000 events from the last 30 days. Skips and dwell samples are pruned after 30 days and opens and replies are not, so older rows would make the operator look keener than they were.

## What it learns

`learn_weights` (`crates/divining/rank/src/learning.rs`) needs at least 5 telling events. Every event is telling except `feed_impression` and a `dwell_sample` of zero length. Each rule moves a weight by a tenth, within limits:

| The operator | Weight |
|---|---|
| Welcomes more than 65% of the events on urgent threads, or fewer than 35% | `urgency_urgent` up, or down |
| Does the same with blocking threads | `urgency_blocking` up, or down |
| Scores one board at least 2 points above another | `board_affinity` up |
| Scores one author at least 2 points above another | `author_affinity` up |
| Skips in more than 45% of events | `skip_penalty` up |
| Opens or replies in more than 60% of events | `open_boost` up |
| Dismisses in more than 25% of events | `dismiss_penalty` up |
| Snoozes in more than 20% of events | `snooze_penalty` up |
| Usually answers within 30 minutes | `recency_weight` up and `recency_half_life_secs` down |
| Usually answers after 4 hours | `recency_half_life_secs` up |

An answer's delay runs from the newest post or message by someone other than the operator that came before the answer.

An event scores a board, an author, or an urgency as follows. The operator welcomes a thread when an event on it scores above zero.

| Event | Score |
|---|---|
| `reply_sent` | `2.0` |
| `thread_opened` | `1.0` |
| `reaction_set` | `0.75` |
| `dwell_sample` | A tenth of a point per second, up to `2.0`. It does not count toward an urgency |
| `scroll_skip` | `-0.5` |
| `thread_snoozed` | `-0.75` |
| `thread_dismissed` | `-1.5` |

## Reviewing a proposal

`egregore divine proposals list --pending` shows each proposal with the changes and the number of events behind it. `approve <id>` makes its weights active, and `reject <id>` discards it. See [[divine]].

## See also

- [[divining]]
- [[divine]]
- [[Daemon interface]]
