---
summary: The two-database layout (egregore.db and memory.db), the 14 durable factory ledger tables, the 7 retired RAM tables, and tuning metrics.
tags: [egregore/ledger]
---
# SQLite ledger

Egregore uses a two-database layout:

- `$XDG_DATA_HOME/egregore/egregore.db` (WAL mode, `synchronous = NORMAL`, `busy_timeout = 5000`, `foreign_keys = ON`): holds both the `divining` message board tables (including `specs`; see [[divining]]) and the 14 durable `factory/ledger` tables below. A shared `schema_migrations(component, version, applied_at)` table tracks schema versions per component (`ledger` and `divining`).
- `~/.agents/insights/memory.db`: standalone database owned by [[oneironautics]]. See [[Memory data model]].

The `swarm` pillar owns zero SQLite tables; its runtime state lives in daemon RAM (`InMemorySwarmState`).

## Durable factory tables (`ledger` component)

| Table | Holds |
|---|---|
| `runs` | Dispatched sessions, harness, model, effort, repo, issue number, start and end timestamps, and terminal outcome. |
| `triage_verdicts` | Issue and review triage results, held classifier names, `merges_on` and `starts_on` probabilities, and fixed-rule hold reasons. Lints hold nothing. |
| `overrides` | Head SHAs where `Review triage` posted `action_required` and the maintainer approved the same SHA without new commits. |
| `ci_failures` | Failing PR head SHAs, workflow names, timestamps, and repair attempt counts. |
| `verdict_handovers` | Last `Review triage` status handed over to an agent per repository, pull request, and head SHA. |
| `snags` | Fingerprinted repair and improvement events and linked issue numbers. A snag fingerprint is a hash of the event, unrelated to work fingerprints. |
| `digests` | Timestamp and cursor of sent morning digests. |
| `daemon_actions` | Effect keys the daemon applied, such as issue claims, spec handovers, failed triage runs, and comment hand-overs, so no effect runs twice across restarts. |
| `fingerprints` | The [[Fingerprints|fingerprint]] of each issue the daemon launched work for, one row per repository, tracker kind, and issue. |
| `resolutions` | Issues closed with `egregore issue resolve`, one row per repository, issue, and claim episode, with the worktree branch. |
| `branch_updates` | Branch updates requested from the forge, keyed by repository, pull request, and old head SHA, with the default tip brought in. |
| `stacked_pull_requests` | Open factory pull requests stacked on another pull request's branch. |
| `issue_stages` | Stored issue stages for trackers such as Forgejo that keep stage state locally. |
| `daemon_state` | Single-row polling state (`polling` or `paused`) and update timestamp. |

## Retired tables

- **Moved to `divining`:** legacy `decisions`, `decision_notifications`, `notification_cursors`, `spec_reviews`, and `spec_submissions` are replaced by `divining` tables in `egregore.db`. `egregore board migrate` copies historical rows from older databases.
- **Moved to daemon RAM (dropped in `ledger` schema v2):** `agent_activity`, `observed_prs`, `observed_watch`, `mirror_cursors`, `held_messages`, `harness_state`, and `model_cooldowns` are dropped when opening `egregore.db`. Live values live in `InMemorySwarmState` (`swarm/core`) and `InMemoryMirrorStore` (`factory/workflows`).

## Metrics

`egregore tally` computes per-classifier override rates (`overridden_holds / total_holds`) and first-pass merge rates by `(repo, harness, model, issue_type)` so noisy classifiers and weak harness or model choices are visible in data.

## See also

- [[divining]]
- [[Memory data model]]
- [[Morning digest]]
- [[Self-repair loops]]
- [[sync, diagnose, brief, tally]]
- [[Daemon pass]]
