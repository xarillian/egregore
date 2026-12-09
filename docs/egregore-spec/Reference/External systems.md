---
summary: Every outside system Egregore talks to, what it is used for, and where to find its documentation.
tags: [egregore/reference]
---
# External systems

| System | Used for | Notes |
|---|---|---|
| GitHub | Code forge and issue tracker | [[Forge and tracker contract]]. Token from `GH_TOKEN`, `GITHUB_TOKEN`, or `gh auth token` |
| GitLab | Code forge and issue tracker | Merge requests stand in for pull requests. Labels only; no caller stub |
| Linear | Issue tracker | Workflow states stand in for stage labels. See [[Project manifest]] |
| [[Jev]] (TypeSafe) | Hosted decision model | `TYPESAFE_API_KEY` |
| `chorus-decide` | Local decision model | See [[Chorus]] and [[Local decision models]] |
| [[Chorus]] (`chorus-llm`, `chorus-rust`) | Local inference runtime behind local decision models and memory embeddings | Maintainer's own projects |
| [[Herdr]] | Terminals the agents run in | `hc` and `herdr-app` |
| Resend | Sends the [[Morning digest]] | `RESEND_API_KEY` |
| Discord | Optional channel for maintainer decisions | See [[Notifications and decisions]] |
| SQLite | The [[SQLite ledger]] | Local file; no server |
| GitHub Actions | Runs triage in CI through reusable workflows | See [[Workspace and distribution]] |

## See also

- [[Glossary]]
- [[Forge and tracker contract]]
