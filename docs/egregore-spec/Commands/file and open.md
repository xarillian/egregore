---
summary: Files an issue in the configured tracker and opens a pull request after local checks.
tags: [egregore/commands]
---
# file and open

Commands: `egregore file` and `egregore open`

`file` creates an issue in the configured tracker with a title, a body file, and optional priority label, issue type, and extra labels. It adds `egregore:triage` only with `--triage`, so follow-ups that coding agents file wait for the maintainer. `open` runs the `preflight` body checks and the advisory lints locally, then opens the pull request on the forge.

## See also

- [[hook]]
- [[Decision-model lints]]
- [[Labels]]
- [[report]]
