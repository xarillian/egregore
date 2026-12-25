---
summary: Runs the project's `verify_cmd` and passes its output through.
tags: [egregore/commands]
---
# verify

Usage: `egregore verify [--repo-path <path>]`

`verify` runs the `verify_cmd` from `.agents/egregore.toml` in the repository and passes its output through. It exits with failure when the command fails. It also fails when the manifest sets no `verify_cmd`, so a CI step cannot pass without checking anything.

The `stop` hook runs the same command when an agent finishes. Egregore's own CI runs `egregore verify`, so the hook and CI read one setting. `verify` always runs the command, whether or not the worktree changed.

A passing `verify` records the content of the worktree, so `stop` skips the command until a file changes. Running `verify_cmd` directly, such as with `cargo xtask check`, records nothing, and `stop` repeats every check.

## See also

- [[hook]]
- [[Project manifest]]
- [[sync, diagnose, brief, tally]]
