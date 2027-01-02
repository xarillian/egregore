---
summary: How egregore state answers questions about agents, pull requests, waits, faults, and changes from egregore.db.
tags: [egregore/commands]
---
# state

- `egregore state "<sql>" [--ledger <path>]`
- `egregore state --new [--ledger <path>]`

`egregore state "<sql>"` runs one read-only SQL statement over `egregore.db` and prints the column names and then each row, separated by tabs. It refuses a statement that writes. `egregore state --help` lists the columns.

| Table | Holds |
|---|---|
| `runs` | One row for each agent run, with its work, stage, state, and how it ended |
| `stalls` | Each stop of a stalled agent, with the reason, its last message, the board thread, and how the stall ended |
| `pull_requests` | Each factory pull request's head, CI, review triage, and state |
| `issues` | Each issue's title and state, and when it opened, closed, and was last updated |
| `waits` | Each thing that work waits for, who it waits on, since when, and until when if known |
| `faults` | Calls that failed, how often, and when each worked again |
| `changes` | Every change to `runs`, `pull_requests`, `waits`, and `faults`, and every other daemon action on agent work, oldest first |
| `issue_steps` | Each issue's last recorded step, who it waits on, and since when. A closed issue keeps its row |
| `step_changes` | Each change of step, oldest first |
| `usage_limits` | Each usage limit a harness reported, with its reset time if it gave one |
| `questions` | Questions servitors asked the aeon, and their answers |
| `open_approvals` | Approvals the operator has not ruled on |

`questions` and `open_approvals` hold times as epoch seconds, and the other tables as UTC text. [[SQLite ledger]] describes the empty values in `step_changes` and `usage_limits`. For example, this statement lists the live agents:

```sh
egregore state "SELECT agent, issue, stage, state FROM runs WHERE ended_at IS NULL"
```

To list what waits on the operator, select by `waits_on`:

```sh
egregore state "SELECT repo, work, reason FROM waits WHERE waits_on = 'operator'"
```

`egregore state --new` prints the changes since the reader's last `--new`, one line each, in the form the daemon log uses. The aeon and the operator each have their own place, so neither consumes the other's changes. A servitor's sandbox does not show it `egregore.db`, so servitors cannot run this command.

## See also

- [[SQLite ledger]]
- [[Daemon log and console]]
- [[Aeon]]
- [[status]]
- [[Work state]]
