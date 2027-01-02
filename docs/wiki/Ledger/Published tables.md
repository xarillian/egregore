---
summary: The tables a mod can query with queryMetrics, what fills them, how they name projects and issues, and the limits of a query.
tags: [egregore/ledger]
---
# Published tables

A mod reads egregore's metrics with `queryMetrics(sql, { since, project })` from the module `egregore`. It runs one `select`, joins included, over thirteen tables whose names egregore keeps. The columns are in `MetricsTables` in `ui/defaults/egregore.d.ts`, with a comment on each one. `PUBLISHED_TABLES` in `crates/foundation/contracts/src/metrics.rs` defines them, and tests fail when either one changes alone.

| Table | One row for | Source |
|---|---|---|
| `skill_uses` | A day, skill, and kind of work | `skill` events in [[Memory data model\|memory.db]] |
| `tokens` | A day, model, and kind of work | `requests` in `memory.db` |
| `sessions` | A day and kind of work | `sessions` in `memory.db`, by start |
| `tool_calls` | A day, tool, and kind of work | `tool_call` events and their results in `memory.db` |
| `reviews` | A day, review, verdict, issue, and pull request | `triage_verdicts` in the [[SQLite ledger]], and the verdicts on `specs` in [[divining]] |
| `answers` | A day, answerer, answer, and issue | `attachment_verdicts` and `questions` in `divining` |
| `snags` | A day, kind, model, and project | `snags` in the ledger, by first occurrence |
| `issues` | An issue | `issues` in the ledger |
| `pull_requests` | A pull request | `pull_requests` in the ledger |
| `runs` | A run of an agent | `runs` in the ledger |
| `step_changes` | A stay of an issue at a step | `step_changes` and `issue_steps` in the ledger |
| `skills` | A skill | The skills that egregore ships, those in the home directory, in `[agents.<role>]` of the machine config, and in each configured project, and those in `skill` events |
| `usage_limits` | A usage limit that a harness reached | `usage_limits` in the ledger |

A kind of work is an agent, a harness, a project, and an issue. No table holds text of a conversation. Only the titles of issues and pull requests are text that a person or an agent wrote.

## How a query runs

The window sends the SQL to the daemon over `MetricsViewer` on `factory.sock`. The daemon (`crates/egregore/src/metrics_viewer.rs`) keeps one isolated in-memory database holding only the published tables and takes these steps for each query:

1. It compiles the SQL on the in-memory database under a read-only authorizer and `PRAGMA query_only = ON`. SQLite reports each published table that the query reads.
2. It refuses any statement that is not one `select` on the published tables, and any parameter other than `:since` and `:project`.
3. It checks whether the machine config or the backing SQLite files (`egregore.db` and `memory.db`, tracked by file identity and `PRAGMA data_version`) changed since the previous query, and clears only the affected cached tables.
4. For each table that the query reads and that is not currently cached, it reads rows from `memory.db`, the ledger, the board, or the skill folders and replaces that table in the in-memory copy. The `skills` table refreshes its installed skill names on every query so added or deleted skill folders appear immediately.
5. It runs the query on the isolated in-memory copy.

The query runs on a copy because an authorizer cannot keep a query away from the stores. SQLite authorizes a read by the name of its table, and `with tokens as (select content from events) select * from tokens` gives the text of conversations the name of a published table. The connection of a query holds nothing but the copy.

| Limit | Value | Past it |
|---|---|---|
| Time, copy included | 5 seconds (`QUERY_TIME_LIMIT`) | The query is stopped, and the promise rejects with the limit |
| Rows | 2,000 (`MAX_ROWS`) | The rest is left out, and `cut_short` is true |
| Size of an answer | 4 MiB | The rest is left out, and `cut_short` is true |
| Size of one value | 64 KiB | The promise rejects |
| Size of a `LIKE` or `GLOB` pattern | 1 KiB | The promise rejects |

Queries wait for each other in a queue of their own, with a connection of their own. A slow query delays no other function of the window, such as Pause.

## Names and times

- **Projects:** a project in the [[Machine config|machine config]] has the name of its repository, such as `egregore`. It keeps its `owner/repo` when two configured projects share the name, or when the name is `other`. A repository outside the config keeps its `owner/repo`. A session in the directory of no configured project is in `other`, and so is a snag that names no `owner/repo`. A change to the config can change a published name.
- **Issues and pull requests:** each value includes its project, such as `egregore#528`, or `egregore/OPS-7` for a Linear issue. A session in `other` has no issue, because the log holds only the number.
- **Agents:** `spec`, `implementation`, `reviewer`, `ci-repair`, `conflict-repair`, `comment-handover`, `aeon`, and `archon:<name>`. Any other session is `bespoke` when the log records that egregore started it, and `outside` when it does not. A session in a plain Herdr terminal, or from before the log had an `origin`, is `outside` too.
- **Times:** each one is in the time zone of the daemon's machine. A duration across a clock change is an hour off.

`:project` takes an `owner/repo` or a published name.

## Gaps in the data

- **Issues:** the daemon stores each issue that the tracker reports as updated. Its first pass after the upgrade reads all of them, and so does the first one after the tracker, team, or Linear project of a project changes. A deleted or moved issue keeps its last state. An issue updated during a read of several pages can be missed until its next update.
- **Pull requests:** one that opened and merged between two observations is missing. Older rows have no `opened`, and the oldest have no `title` or `merged` either.
- **Issue triage:** the ledger holds the number alone, also for Linear. The verdict names no issue when no recorded issue has that number, or when several Linear issues do.
- **Answers:** a thread that is about no recorded issue or pull request has no issue. A thread that names no repository is in `other`. On GitLab, a merge request and an issue can have the same number. The merge request is taken when the thread does not say which of the two it is about.
- **Runs:** `ended` is empty for the outcome `unknown`, because nobody saw the end of that run. A run with the outcome `gone` ends when its process finished, or at the time of the pass that found its terminal gone when that is unknown.
- **Step changes:** the first row of an issue begins when egregore first saw it. The last one ends when the issue closes.

- **Skills:** a skill that only a project's own `[agents.<role>]` names from outside `.agents/skills` is missing until an agent uses it. A skill that was deleted stays while the log has a use of it. The table holds names only.

## See also

- [[SQLite ledger]]
- [[Memory data model]]
- [[Desktop window]]
- [[Capabilities and IPC]]
