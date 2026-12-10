---
summary: Every table in the operational ledger and the tuning metrics computed from it.
tags: [egregore/ledger]
---
# SQLite ledger

Egregore stores operational history in `~/.local/share/egregore/egregore.db` using SQLite WAL mode. Its tables include:

- `runs`: dispatched sessions, harness, model, effort, repo, issue number, start and end timestamps, terminal outcome.
- `triage_verdicts`: issue and review triage results, the names of held classifiers, `merges_on`/`starts_on` probabilities, and fixed-rule hold reasons. Lints hold nothing, so they never appear among the held classifiers.
- `overrides`: head SHAs where `Review triage` posted `action_required` and the maintainer then approved the same SHA without pushing new commits.
- `ci_failures`: failing PR head SHAs, workflow names, timestamps, and repair attempt counts.
- `harness_state`: active slots, recent rate-limit hits, and cooldown expiration timestamps.
- `snags`: fingerprinted repair and improvement events and linked issue numbers. A snag's fingerprint is a hash of the event, unrelated to work fingerprints.
- `fingerprints`: the [[Fingerprints|fingerprint]] of each issue the daemon launched work for, one row per repository, tracker kind, and issue, with when it was minted. The first row recorded wins, and the daemon reads only the rows of the project's current tracker.
- `agent_activity`: each live agent's last state, status message, and foreground command, and when it last changed. See [[Stall watch]].
- `daemon_actions`: effect keys the daemon applied, such as issue claims, spec handovers, and each comment handed over or skipped, so no effect runs twice across restarts.
- `branch_updates`: branch updates the daemon asked the forge for, one row per repository, pull request, and head it updated from, with the tip it brought in, so the agent hears once the new head shows and the queue knows which update is still landing.
- `held_messages`: messages for idle agents that waited for a harness slot in the latest pass, per repository, each with its terminal, what it is about, why it waits, and when it was first held.
- `stacked_pull_requests`: open factory pull requests stacked on another pull request's branch, one row per repository, pull request, and base it was recorded on.
- `spec_submissions`: specs submitted with `egregore spec submit`, one row per repository, issue, and claim episode, with the default-branch commit the spec was written against.
- `resolutions`: issues closed with `egregore resolve`, one row per repository, issue, and claim episode, with the worktree branch the agent ran on. The daemon reads the stored issue with the project's configured tracker.
- `decisions`: agent questions asked with `egregore ask` (and conversational answers recorded with `egregore decisions record`), with the project, tracker kind, issue, asking terminal, question, why now, options, recommendation, context, requested files and their reasons, the forge, repository, and issue links and the issue title taken at ask time, timestamps, answer, and delivery status. Rows written before a column existed read back with it empty.
- `model_cooldowns`: per-`(harness, model)` cooldown deadlines and error reasons for demiurge model fallback.
- `spec_reviews`: demiurge spec review verdicts (`approved` or `revised`) per repository, issue, and claim episode.
- `decision_notifications`: external channel and message IDs for decision notifications sent by `[notify]` adapters.
- `notification_cursors`: latest external message ID processed per notification channel during read-only reply polling.
- `digests`: timestamp and cursor of sent morning digests.

`egregore tally` computes per-classifier override rates (`overridden_holds / total_holds`) and first-pass merge rates by `(repo, harness, model, issue_type)` so noisy classifiers and weak harness and model choices are visible in data.

## See also

- [[Morning digest]]
- [[Self-repair loops]]
- [[sync, diagnose, brief, tally]]
- [[Daemon pass]]
