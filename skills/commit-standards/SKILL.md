---
name: commit-standards
description: Use when creating a commit message for this repository.
---

# Commit Standards

Use Conventional Commits style: `type(scope): subject`.

- **Type:**
  - `feat`,
  - `fix`,
  - `refactor`,
  - `perf`,
  - `test`,
  - `docs`,
  - `build`,
  - `ci`,
  - `style`,
  - `revert`.
  - `chore` when nothing else fits.
- **Scope:** the workspace the change lives in (for example the crate or directory). Omit it when the change spans the workspace.
- **Subject:** imperative, lowercase, no period, about 60 characters. Name the outcome directly.
- **One idea per commit.** If two types fit, it is two commits.
- **Body only when the why is not obvious.** Prose scoped to 72 characters max.
- **Breaking changes** get `!` after the scope and a `BREAKING CHANGE:` footer.

## Examples

```
feat(core): key providers by enum instead of string
```

```
feat(core): route deliveries through the provider registry

Providers were matched by string at each call site, so a typo compiled
fine and failed at runtime. An enum key makes the compiler catch it.
```
