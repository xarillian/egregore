---
summary: The two-database layout (egregore.db and memory.db), the factory ledger tables, the state and changes the aeon reads, the retired tables, and tuning metrics.
tags: [egregore/ledger]
---
# SQLite ledger

Egregore uses a two-database layout:

- `$XDG_DATA_HOME/egregore/egregore.db` (WAL mode, `synchronous = NORMAL`, `busy_timeout = 5000`, `foreign_keys = ON`): holds the `divining` message board tables (including `specs` and `work_reactions`, see [[divining]]), the `swarm` archon tables (`crates/swarm/store`), and the `crates/factory/ledger` tables below. A shared `schema_migrations(component, version, applied_at)` table tracks schema versions per component (`ledger`, `divining`, and `swarm`).
- `~/.local/state/oneironautics/memory.db`: standalone database owned by [[oneironautics]]. See [[Memory data model]].

Transient swarm working state, such as servitor activity marks, held messages, and cooldowns, lives in daemon RAM (`InMemorySwarmState`). Durable state for archons (long-lived persistent agents, including `aeon`) lives in the `swarm` tables below.

## Archon tables (`swarm` component)

| Table | Holds |
|---|---|
| `archons` | Each archon's lifecycle (`resident` or `on_demand`), runtime state, terminal address, active harness session ID (cleared once in `swarm` schema v3, when every archon moved to one sandbox), context token count, failure counter, daily refused-wake counter, and `retired_at`, the time at which the archon left the config. |
| `archon_mailbox` | Durable deduplicated mailbox items (`waking` or `passive`), peer identity and role, thread ID, reply channel command, status (`pending`, `in_flight`, `answered`, `dismissed`, `expired`), batch assignment, and reoffer count. |
| `archon_wake_batches` | Wake batch history, trigger kind, `wake_source` (`other_agent` or `exempt`, added in `swarm` schema v2 with older rows defaulting to `exempt`), disposition counts, token counts, cost in micro-USD, error text, and the turns and cost that the terminal had counted when the wake reached it. |
| `archon_schedules` | Durable schedule watermarks (`launched_at`, `last_fired_at`, `last_boundary`, `next_due_at`) for `aeon` and scheduled archons. An edited schedule changes `next_due_at`, and the row goes when the archon loses its schedule or is retired. |
| `archon_alarms` | One-shot alarms (`fire_at`, `reason`, `status`) that wake archons when due. An archon schedules its own, and the daemon schedules one for each new worktree. |
| `archon_pacing` | Pairwise exponential backoff state per `(agent_name, peer_id, thread_id)`. |
| `archon_muted_peers` | Per-archon muted peers whose messages do not trigger wakes. |
| `archon_briefings` | Expiring keyed operator briefings injected into wake envelopes. |
| `archon_action_ledger` | Outbound board writes and mailbox closures recorded for idempotency checks on retries and reoffers. |

## State tables

These hold the factory as the daemon last saw it. [[state]] reads them. Times are UTC text.

| Table | Holds |
|---|---|
| `runs` | One row for each agent run: its repository, issue or pull request, stage, agent, terminal, harness, the model that egregore asked for, worktree, state and since when, status message, start, end, and outcome. The fingerprint, the session ID, and the transcript path were added in `ledger` schema v9. |
| `run_models` | One row for each model that answered a run, by the ID that the harness writes in the transcript, such as `claude-opus-5-6` where `runs.model` says `opus`. A run whose model changed has several rows, and a run that got no answer has none. The models of subagents are left out. Added in `ledger` schema v14. |
| `stalls` | One row for each run that the [[Stall watch#After a stop\|stall watch]] stopped: when and why, the step the agent owed, the report, its last message, the head of its pull request, how many times its session did not start working in time (added in schema v10), why the session could not be resumed, the board thread, and how and when the stall ended. An open stall has no `ended_at`. A stall whose issue the operator sent back has the outcome `sent_back` while it is still open. Added in `ledger` schema v9. |
| `pull_requests` | Each factory pull request's issue, title, head SHA, CI, review triage verdict, state, and when it opened and merged. `opened_at`, added in `ledger` schema v8, is empty on older rows. |
| `issues` | Each issue of a project as its tracker last held it: the title, the state, and when it opened, closed, and was last updated. Added in `ledger` schema v8. Only the [[Published tables]] read it. |
| `waits` | One row for each work and condition: the reason, who it waits on, since when, and until when if known. A row is deleted when the wait ends. See [[Work state]]. |
| `faults` | Calls that failed, with the error, when it was first and last seen, in how many passes, and when it cleared. |
| `changes` | Every change to the tables above except `run_models`, `stalls`, and `issues`, and every other daemon action on agent work, with the old and new values and the reason. |
| `change_reads` | The last change each reader of `egregore state --new` has seen. |
| `issue_steps` | Each issue's [[Work state\|step]], who it waits on, and since when, as last recorded. A closed issue keeps its row. |
| `step_changes` | One row for each change of step: the issue, the old and new step, who the issue waited on in the step it left, and when the pass saw the change. |
| `usage_limits` | Each usage limit that a harness reported: the harness, the reset time it gave, and when egregore recorded it. |

The daemon writes a state row and its `changes` row in one transaction, then prints the [[Daemon log and console|daemon log]] line from the committed row.

A run ends when Herdr says its terminal finished. It ends at the time of the pass that found it gone when Herdr gives no finish time, or gives one before the run started or after that pass.

This query lists the models that worked on issue 42, by stage. A repair run has a pull request and no issue, so the query finds it through `pull_requests`:

```sql
SELECT stage, harness, run_models.model FROM runs JOIN run_models ON run_models.run = runs.id
WHERE repo = 'owner/repo' AND (issue = '#42' OR pull_request IN (
    SELECT number FROM pull_requests WHERE pull_requests.repo = runs.repo AND pull_requests.issue = 42))
ORDER BY runs.id;
```

The daemon reads new transcript bytes every 5 seconds from each reported session's own transcript, keeping a per-file offset so mid-round model switches are not missed, and records the observed models in `run_models` on the next pass or observation even if the run has already ended. A model is missing only when a session never reported its transcript path or ended before a 5-second read saw its response.

`step_changes` needs care in a query:

- A row without `old` is the first time egregore saw the issue. Upgrading writes one such row for each issue on the first pass, so leave these rows out of time-in-step figures.
- `waited_on` is empty when the issue waited on no one, and on a row without `old`.
- An issue that leaves the queue without a merged pull request gets no last row.
- An issue that stays open after its pull request merges goes from `merged` back to `implementation`, as `egregore status` shows it.

`usage_limits` holds one row for each harness and reset time, so two agents on one limit add one row. A report without a reset time adds a row each time. The cooldown end that `default_cooldown_minutes` gives is not a reset time, so it is never stored. An agent that does not start in time adds no row.

Each pass and each observation asks the tracker for the issues updated since the newest `updated_at` in `issues`. The first one reads every issue, and so does the first one after the project's tracker, team, or Linear project changes. `issue_sources` holds which of these the last read used.

## Other factory tables (`ledger` component)

| Table | Holds |
|---|---|
| `triage_verdicts` | Issue and review triage results, whether the operator sent the issue back (`sent_back_by`), held classifier names, `merges_on` and `starts_on` probabilities, fixed-rule hold reasons, and the status description of a review verdict. Where [[triage review#Where it runs\|review triage runs in the daemon]], the latest row of a head is the verdict that merges and hand-overs read. Lint results are not recorded. |
| `overrides` | Head SHAs where `Review triage` posted `action_required` and the maintainer approved the same SHA without new commits. |
| `ci_failures` | Failing PR head SHAs, workflow names, timestamps, and repair attempt counts. |
| `verdict_handovers` | Last `Review triage` verdict handed over to an agent per repository, pull request, and head SHA, and whether it came from the forge or from this ledger. |
| `snags` | Fingerprinted repair and improvement events, the project each is about, and linked issue numbers. `reporter` names the agent whose socket the snag came through, and is empty for a snag recorded without the daemon. A snag fingerprint is a hash of the event, unrelated to work fingerprints. |
| `daemon_actions` | Effect keys the daemon applied, such as issue claims, spec handovers, failed triage runs, logged CI repair waits, comment hand-overs, and cooldowns that the operator ended, the failed status posts it logged, and when and why it last failed to judge a pull request's head, until that head gets a verdict, so no effect runs twice across restarts. |
| `fingerprints` | The [[Fingerprints|fingerprint]] of each issue the daemon launched work for, one row per repository, tracker kind, and issue. |
| `pull_request_fingerprints` | The [[Fingerprints#Pull request fingerprints|fingerprint]] of each pull request that a repair took and no issue's fingerprint covers, one row per repository and pull request, added in `ledger` schema v6. |
| `archon_worktrees` | The worktree of each branch that an [[Archons|archon]] owns, one row per repository and branch, with the archon, the path, and the fingerprint, added in `ledger` schema v7. The daemon deletes the row when it removes the worktree. |
| `resolutions` | Issues closed with `egregore issue resolve`, one row per repository, issue, and claim episode, with the worktree branch. |
| `branch_updates` | Branch updates requested from the forge, keyed by repository, pull request, and old head SHA, with the default tip brought in. |
| `stacked_pull_requests` | Open factory pull requests stacked on another pull request's branch. |
| `issue_stages` | Stored issue stages for trackers such as Forgejo that keep stage state locally. |
| `issue_choices` | What the operator chose about each issue (see [[Issue control]]), as JSON: whether the queue lists it, when they paused or held it, and the start that no agent took. The daemon deletes the row once the issue is closed. Added in `ledger` schema v11. |
| `pull_request_changes` | The last change that the operator made to each held pull request in the window (see [[Pull request control]]): the head that they saw, the action, the undo time, and whether it waits, was applied, or was not, with the reason. The daemon deletes the row once the pull request is closed. Added in `ledger` schema v12. |
| `issue_changes` | The last change of each issue: the action, the choice that an undo restores, when the undo time ends, and whether it waits, applied, or was not applied. An ID is never used twice. Added in `ledger` schema v11. |
| `change_reviews` | One row for each [[Adversarial review\|adversarial review]], by repository, issue, claim, and number: the branch, the commit, the author's and the reviewer's harness and model, the reviewer's terminal, the state, the failed starts in a row, the board question and its case, and the times. Added in `ledger` schema v13. |
| `review_findings` | One row for each finding of a review: its number, title, and text, and what the implementing agent answered. Added in `ledger` schema v13. |
| `daemon_state` | Single-row polling state and update timestamp. `polling` is 1 for Play, and `stopped` tells Stop apart from Pause. `Stopped` keeps `polling` at 0, so an older build reads it as paused. |
| `stop_requests` | One row for each agent that was asked to stop: its terminal, name, and the times it was asked and resumed. Setting the polling state deletes the resumed rows, and each observation deletes the rows of closed terminals. |

## Retired tables

- **Moved to `divining`:** `decisions`, `decision_notifications`, `notification_cursors`, `spec_reviews`, and `spec_submissions` are replaced by `divining` tables in `egregore.db`. `egregore divine migrate` copies historical rows from older databases.
- **Dropped in `ledger` schema v2:** `agent_activity`, `observed_prs`, `observed_watch`, `mirror_cursors`, `held_messages`, `harness_state`, and `model_cooldowns`. The state tables above, added in v3, hold what the daemon observes of agents and pull requests. The rest lives in `InMemorySwarmState` (`crates/swarm/core`) and `InMemoryMirrorStore` (`crates/factory/workflows`).
- **Left in place:** databases from earlier releases keep `digests`, the times of sent morning digests, and its rows. Nothing reads or writes them, and a new database has no such table.
- **Runs from before v3** have the outcome `unknown`, because earlier releases never recorded how a run ended. For such a run that was still open, `ended_at` is the time of the upgrade.

## Metrics

`egregore tally` computes per-classifier override rates (`overridden_holds / total_holds`) and first-pass merge rates by `(repo, harness, model, issue_type)` so noisy classifiers and weak harness or model choices are visible in data.

## See also

- [[state]]
- [[Daemon log and console]]
- [[divining]]
- [[Memory data model]]
- [[Published tables]]
- [[Self-repair loops]]
- [[sync, diagnose, tally]]
- [[Daemon pass]]
