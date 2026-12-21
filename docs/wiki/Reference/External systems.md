---
summary: Every outside system Egregore talks to, what it is used for, and where to find its documentation.
tags: [egregore/reference]
---
# External systems

| System | Used for | Notes |
|---|---|---|
| GitHub | Code forge and issue tracker | [[Forge and tracker contract]]. Credentials from [[Secrets]] |
| GitLab | Code forge and issue tracker | Merge requests stand in for pull requests. Labels only; no caller stub |
| Linear | Issue tracker | Workflow states stand in for stage labels. See [[Project manifest]] |
| [[Jev]] (TypeSafe) | Hosted decision model | `TYPESAFE_API_KEY` |
| `chorus-decide` | Local decision model | See [[Chorus]] and [[Local decision models]] |
| [[Chorus]] (`chorus-llm`, `chorus-rust`) | Local inference runtime behind local decision models | Maintainer's own projects |
| [[Herdr]] | Terminals the agents run in | `hc` and `herdr-app` |
| Cap'n Proto | Inter-pillar and cross-process RPC with object capabilities | See [[Capabilities and IPC]] |
| Resend | Sends the [[Morning digest]] | `RESEND_API_KEY` |
| Discord | Optional DM bridge for `divining` threads and verdict replies | See [[Divining bridges]] |
| SQLite | `egregore.db` (`divining` and durable factory ledger) and `memory.db` (`oneironautics`) | Local WAL files; `swarm` owns zero SQLite tables |
| GitHub Actions and Forgejo Actions | Runs review triage in CI through reusable workflows | See [[Workspace and distribution]] |

## See also

- [[Glossary]]
- [[Forge and tracker contract]]
- [[Capabilities and IPC]]
