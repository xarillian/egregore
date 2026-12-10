---
summary: Starts the dispatch and cleanup daemon, and decides which projects it polls.
tags: [egregore/commands]
---
# run

Usage: `egregore run [--once] [--all]`

Local dispatch and cleanup daemon. The machine config (`~/.config/egregore/config.toml`, or `--config`) supplies harnesses, role pools, schedule, and decision models wherever the daemon starts. The directory it starts in decides which projects it polls:

- **Inside a project checkout**, the daemon polls that repository alone. A directory is inside a project when the root of its git checkout holds `.agents/egregore.toml`, and a worktree of the project counts. The project's settings come from the main checkout's `.agents/egregore.toml`, so a worktree's edits to its own manifest do not change the run. The slug and path come from the `[[projects]]` entry whose `path` is the main checkout, or else from the checkout's `origin` remote. A remote that names no `owner/repo` is an error that names the remote.
- **Outside any project, or with `--all`**, the daemon polls the machine config's `[[projects]]` list.

Nothing stops a daemon started inside a project from running beside an `--all` daemon, and then both poll that project.

Startup refuses to run while any project it would poll has no `[pickup]` section, and the error lists every such project with its manifest path (see [[Pickup filter]]). A bare `egregore` runs the same check before it launches the demiurge or the daemon. It then validates the machine config, project manifests, required forge and tracker tokens, SQLite ledger, and daemon log before entering the loop. Once in loop mode, pass, sleep inhibitor, digest, wait, and log errors do not stop the daemon. On a global pass error, the daemon logs the failure (writing to stderr if the log itself fails), reconciles the sleep inhibitor against live terminals when `hc` responds or leaves it unchanged when `hc` fails, skips the digest for that pass, and waits for the next pass. A failed digest leaves the cursor unchanged so the next pass in `[digest].hour` retries it. A failed wait still sleeps out the remaining poll interval. With `--once`, any pass, sleep inhibitor, digest, or log error exits non-zero.

## See also

- [[Pickup filter]]
- [[Daemon pass]]
- [[Daemon log and console]]
- [[status]]
- [[Usage optimization]]
- [[Harness slots]]
