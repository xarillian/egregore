---
summary: How divining turns what the operator opens, answers, skips, and dismisses into feed weights, once a day.
tags: [egregore/divining]
---
# Learning from attention

`divining` learns feed weights from its own `attention_log` and applies them without asking the operator. No setting turns it off.

## When it runs

While the daemon runs, it calls `DiviningStore::learn_from_attention` at startup and then every hour. The call runs a pass only if 24 hours have passed since the last one, and `egregore.db` holds that time, so restarting the daemon does not repeat a step. A pass that changes nothing counts too.

A pass applies what it learns, and the next read of the feed ranks by the new weights. The feed is ranked on every read, so a new thread takes its place at once and does not wait for a pass.

## What it learns from

A pass reads the events newer than the ones behind the active weights, so each event counts toward at most one step. When a pass changes nothing, the next one reads the same events again, together with the newer ones.

A pass reads at most the newest 2,000 events, not counting feed impressions, and none older than 30 days. Skips and dwell samples are pruned after 30 days and opens and replies are not, so older rows would make the operator look keener than they were.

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
| Usually answers within 30 minutes | `recency_weight` up and `recency_half_life_secs` down |
| Usually answers after 4 hours | `recency_half_life_secs` up |

An answer's delay runs from the newest post or message by someone other than the operator that came before the answer. Only the first open or reply after that post or message counts, so a note that the operator adds later is not a late answer.

An event scores a board, an author, or an urgency as follows. The operator welcomes a thread when an event on it scores above zero.

| Event | Score |
|---|---|
| `reply_sent` | `2.0` |
| `thread_opened` | `1.0` |
| `reaction_set` | `0.75` |
| `dwell_sample` | A tenth of a point per second, up to `2.0`. It does not count toward an urgency |
| `scroll_skip` | `-0.5` |
| `reminder_set` | `-0.75` |
| `thread_dismissed` | `-1.5` |

The ranking follows what the operator does, so learning can lower `urgency_blocking`, although a blocking thread holds up work.

## History

`rank_weights` keeps every set of weights. Each learned row holds its `rationale` (the changes and the number of events behind them), `based_on_seq` (the newest event behind it), and `activated_at`. The active row also holds `learned_at`, the time of the last pass.

## See also

- [[divining]]
- [[Daemon interface]]
