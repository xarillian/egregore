---
summary: Records tool failures, stale docs, and workflow friction in the ledger and files snag issues.
tags: [egregore/commands]
---
# report

Usage: `egregore snag --kind repair|improvement [--project <owner/repo> | --repo-path <path>] [--repo <owner/repo>] [--model <id>] [--hypothesis "<cause>"] [--no-issue] [--ledger <path>] "<summary>"`

Records tool failures, stale documentation, host quirks, and workflow friction in SQLite. See [[Self-repair loops]]. `snag` files a new snag where the `[snags]` table of the project that it is about points. A project without `.agents/egregore.toml` keeps its snags in the local ledger, so a private repository's friction never reaches a public tracker by default. A filed snag issue waits unqueued until someone writes its acceptance criteria and queues it for triage, as [[Self-repair loops]] describes.

## The project of a snag

- **Default:** the project of the current directory, or of the checkout that `--repo-path` names. The ledger records its `origin` repository, or the name that `--repo` gives.
- **`--project <owner/repo>`:** the project with that name in a `[projects."<owner>/<repo>"]` table of the [[Machine config]], in any case. The ledger records the snag under that name. The command refuses `--project` together with `--repo` or `--repo-path`.
- **`--no-issue`:** for a snag about no project, such as a rate limit of `gh`. The snag stays in the ledger, and no issue is filed.

When the machine config does not list the name, the command fails, prints the known names, and records nothing. It also fails when `--project` is set and no machine config exists.

## The issue

The issue's body comes from the project's `snag` [[Templates|template]]. When the template has a placeholder that egregore does not fill in, the snag is still filed with the placeholder as written, and `snag` prints a warning that names the placeholder and the file. When the template cannot be read, the snag stays in the ledger and the note names the file.

## From an agent's socket

A [[Servitor sandbox]] hides `egregore.db`, the machine config, and the checkouts of other projects. With `EGREGORE_BOARD_SOCKET` set, `egregore snag` therefore sends the snag to the daemon through that socket. The daemon records the snag in the real database with the agent's name as `reporter`, and files the issue.

- Without `--project`, a servitor's snag goes to the project that the daemon launched the servitor for, whatever the current directory is.
- Without `--project`, a snag of the aeon or an archon goes to the project of the current directory. When the machine config does not list that project, `egregore snag` reads the manifest and files the issue itself, as it does without the socket. If the manifest files no issue, the snag still goes to the daemon's database.
- The command refuses `--ledger`, because the daemon chooses the database. It refuses `--repo-path` and `--repo`, because the daemon chooses the project.
- The daemon refuses a summary or a hypothesis of more than 4,000 characters, and a model or a project name of more than 200.
- When the tracker or the project's `snag` template stops the daemon from filing the issue, the daemon records the snag without one and logs the reason, because the agent cannot fix either from its sandbox.
- When no daemon answers at the socket, the command fails and records nothing. It never opens a local `egregore.db`.
- When the daemon takes the snag but gives no answer within two minutes, or its connection drops, the command fails and says that the snag may still have been recorded and filed.

## See also

- [[Self-repair loops]]
- [[Shared skills]]
- [[SQLite ledger]]
- [[Templates]]
