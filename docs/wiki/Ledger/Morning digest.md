---
summary: The daily email of activity, factory tuning, and recent snags.
tags: [egregore/ledger]
---
# Morning digest

`egregore brief` prints the digest, and `egregore brief --send` emails it through the Resend API. The daemon also sends it once a day, from the first pass that runs during the hour `[digest].hour` in `America/Regina`. It skips the send when `[digest].enabled` is false or when no API key or recipient is set. Each digest covers activity since the previous entry in `digests`. The API key is `RESEND_API_KEY`, read as [[Secrets]] describes. When the digest is enabled and has an hour and a recipient, but the key is not set, the daemon warns at startup. The recipient comes from `--to`, `[digest].to`, or `EGREGORE_DIGEST_TO`. Secrets never live in the repository.

The digest has three sections:

1. **Activity:** runs started, issue triages, review triages, and CI repair attempts.
2. **Factory tuning:** review classifiers by override rate (overrides over holds) per repository.
3. **Recent snags:** each snag's kind, count, repository, model, linked issue, and summary.

## See also

- [[SQLite ledger]]
- [[sync, diagnose, brief, tally]]
