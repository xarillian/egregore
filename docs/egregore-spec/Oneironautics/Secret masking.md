---
summary: The fail-closed scan that redacts secrets before anything is written to the database.
tags: [egregore/oneironautics]
---
# Secret masking

Agents see tokens, keys, and credentials, and transcripts record them. `oneironautics` scans every text with `betterleaks` before it is stored. The `betterleaks` arguments live in the shared `egregore-betterleaks` crate, which the agents' [[Secret guard]] also scans with, so both find the same secrets.

## What is masked

- Every event in a batch, as one scan.
- Session titles.
- The text of each recorded fact.
- Any `memory query` statement that writes.

## How a finding is replaced

`betterleaks` reports each finding with a rule id, a match, the secret, and its lines.

- When the secret appears verbatim in the text, only the secret becomes `[masked: <rule id>]`, and the text around it stays.
- When the finding was decoded from another form, the whole line or lines become `[masked: <rule id>]`.

## Fail closed

If `betterleaks` is missing, exits with an error, or returns output that is not JSON, masking fails and nothing is written. The hook reports the reason on stderr and the agent carries on. A machine without `betterleaks` therefore keeps no memory, which is the intent.

## See also

- [[Session ingestion]]
- [[Facts and pins]]
- [[memory CLI]]
- [[Memory setup]]
- [[Secret guard]]
