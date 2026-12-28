---
summary: Rebuilds the installed egregore binary, and an oneironautics or egregore-ui beside it, from the newest origin/main commit.
tags: [egregore/commands]
---
# update

Usage: `egregore update`

Reads the head of `main` in `xarillian/egregore` with `git ls-remote` and installs that commit over the installed binaries. The running binary must live in a `bin/` directory, whose parent is the install root.

## Packages

| Package | Updated | Installed commit read from |
|---|---|---|
| `egregore` | Always | The running binary |
| `oneironautics` | When `bin/oneironautics` sits beside the running binary. `update` never installs it on a machine that lacks it | `oneironautics --version` |
| `egregore-ui` | When `bin/egregore-ui` sits beside the running binary, on the same terms. See [[Desktop window]] | `egregore-ui --version` |

Only a package whose commit differs from the head is built. A binary that names no commit, such as an `oneironautics` installed before it recorded one, is rebuilt. When every package is at the head, `update` runs no build.

An `egregore` from before `update` covered a companion leaves that one alone. Run `egregore update` a second time to bring it to the same commit.

## Build, then install

1. **Build.** `cargo install --locked --force --git ... --rev <commit>` installs each outdated package into a scratch root under the temp directory, with one shared `--target-dir`. A failed build stops here: no installed binary changes, and the command exits non-zero and names the package.
2. **Install.** The same command runs for each package against the real root. Cargo finds the package built and only copies the binary.

A failure in the second step, such as a full disk, can leave one binary updated and the other not. The command names the package, and the next `egregore update` finishes the job.

Running sessions and a running daemon keep the build they started with until they restart.

## See also

- [[CLI reference]]
- [[Memory setup]]
- [[Workspace and distribution]]
