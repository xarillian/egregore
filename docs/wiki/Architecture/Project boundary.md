---
summary: Which responsibilities stay in each project repository and which belong to Egregore.
tags: [egregore/architecture]
---
# Project boundary

Each project owns domain correctness, and Egregore owns delivery orchestration.

| Owner | Responsibility | Artifacts |
|---|---|---|
| Project repository | Domain correctness and safety checks | Test suite (`verify_cmd`), linters, domain static rules (`review_rules_cmd`, `guard_cmd`), `.agents/guardrails`, `.agents/protected`, `.agents/classifiers/`, `.agents/lints/`, `.agents/archons/`, `.agents/templates/`, `.agents/egregore.toml` |
| Egregore | Delivery orchestration and process quality | Issue and review triage runners, Jev client, guardrail enforcement, worktree lifecycle, harness scheduling, PR and commit formatting checks, CI self-repair, snag intake, SQLite ledger, email digest |

Keeping domain rules inside each repository ensures any contributor can build and verify the project without Egregore installed. Egregore invokes project checks through `.agents/egregore.toml` rather than hardcoding language rules.

A project's files cannot widen what runs on the machine. An archon from `.agents/archons/` stays within the project unless the machine config approves more. See [[Archons#What a project's archon may reach]].

## Resolving the config of a folder

`crates/config` is the only code that reads or writes the machine config and the manifest. Three of its functions serve a program that shows or changes config:

- `ResolvedConfig::for_space(folder)` returns the machine config and the project that apply to a folder. It finds the main checkout through git's own files, so a worktree resolves to its project wherever the worktree is. Either part can be absent. A file that exists and does not parse is an error.
- `subscribe` calls back with the resolved config at the start and after each change to its value, whichever program or editor made the change.
- `set_value` changes one key and keeps the file's comments, order, and symlink. It refuses a value the file would not load with, and leaves the file as it was.

`ResolvedConfig` applies the machine config's [[Machine config#Defaults for every project|`[defaults]`]] to the project it returns. Review triage in CI reads the manifest alone.

Commands that check a branch, such as [[verify]], [[hook]], and [[triage review]], read the manifest of the checkout they are given instead. A branch that changes the manifest is judged by its own copy.

## See also

- [[Glossary]]
- [[Workspace and distribution]]
- [[Project manifest]]
- [[Shared skills]]
