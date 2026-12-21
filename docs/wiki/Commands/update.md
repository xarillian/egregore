---
summary: Reinstalls the running egregore binary from the newest origin/main commit.
tags: [egregore/commands]
---
# update

Usage: `egregore update`

Queries `origin/main` in `xarillian/egregore` via `git ls-remote`, compares it against the commit embedded in `egregore --version`, and runs `cargo install --locked --force --git ... --rev <commit> --root <root> egregore` over the running binary when a newer commit exists. Requires the running binary to live under a `bin/` directory.

## See also

- [[CLI reference]]
- [[Workspace and distribution]]
