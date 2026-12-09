---
summary: Which responsibilities stay in each project repository and which belong to Egregore.
tags: [egregore/architecture]
---
# Project boundary

Each project owns domain correctness, and Egregore owns delivery orchestration.

| Owner | Responsibility | Artifacts |
|---|---|---|
| Project repository | Domain correctness and safety checks | Test suite (`verify_cmd`), linters, domain static rules (`review_rules_cmd`, `guard_cmd`), `.agents/guardrails`, `.agents/protected`, `.agents/classifiers/`, `.agents/lints/`, `.agents/egregore.toml` |
| Egregore | Delivery orchestration and process quality | Issue and review triage runners, Jev client, guardrail enforcement, worktree lifecycle, harness scheduling, PR and commit formatting checks, CI self-repair, snag intake, SQLite ledger, email digest |

Keeping domain rules inside each repository ensures any contributor can build and verify the project without Egregore installed. Egregore invokes project checks through `.agents/egregore.toml` rather than hardcoding language rules.

## See also

- [[Glossary]]
- [[Workspace and distribution]]
- [[Project manifest]]
- [[Shared skills]]
