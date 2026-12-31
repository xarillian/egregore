---
summary: How the daemon repairs a failing pull request without interrupting active runs.
tags: [egregore/workflows]
---
# CI repair

Egregore repairs the failing CI of every pull request in the project's filter, whether a person or an agent opened it, without interrupting active runs or fighting in-flight CI. For each open PR with a failed workflow or a failed `Lints` status on its current head, the daemon acts only when all of these hold:

1. The failed workflow is not `Review triage`.
2. No newer run of that workflow has started on the PR.
3. The maintainer has not approved a head whose lints failed.
4. The workflow has been failing on the pull request for the manifest's `[ci] repair_delay_minutes` (default `10`). See [[#When the delay starts]].
5. The pull request is in the filter (see [[#Which pull requests are repaired]]), and no agent carrying its [[Fingerprints|fingerprint]] is busy or stopped on an error.
6. Fewer than the manifest's `[ci] max_repair_attempts` (default `2`) repairs have run for that head.

A failed `Lints` status is repaired before a failed workflow, and both count toward the same attempts. Only a `Lints failed:` status from a trusted creator starts a repair (see [[Decision-model lints#In CI]]). The agent gets the lint report on the head, or the status description and a pointer to `egregore lint` when no usable report exists. A report that cannot be read delays the repair a pass. A change that review triage sends back follows its own rules (see [[#A change that review triage sends back]]). On GitLab, a failed pipeline is left alone while the lints hold the change or could not judge it. A `Review triage` hold that the daemon posts also fails the pipeline of a GitLab head, and that failure alone starts no repair (see [[#A held head on GitLab]]).

When an idle or done agent carries the fingerprint, the daemon sends it a message with `hc send` naming the pull request, head SHA, failing workflow, and failed run URL, without launching a new agent. The message waits for a later pass while the agent's harness has no [[Harness slots|slot]] to give. When no live agent carries it, the daemon launches a repair agent with that fingerprint in the checkout whose git directory carries it. When no checkout carries it, the daemon creates a `pr-<number>` worktree at the pull request's pushed head, tracking `origin/<head>`. A local branch behind that head fast-forwards. When a local branch diverged from that head, or has commits that were never pushed, the daemon launches no agent and keeps the branch with its commits. The same holds for a `pr-<number>` worktree that is no longer on the branch. The daemon logs an `open worktree` fault each pass and repairs the other pull requests. When a directory without the fingerprint, such as the main checkout, has the branch checked out, the repair waits, and the condition `checked_out_elsewhere` names that directory. An agent carrying the fingerprint that stopped on an error holds the work: the issue has the condition `agent_errored` until someone closes that agent.

When an [[Archons|archon]] owns the branch, the repair goes to its mailbox instead. It takes no slot, starts no agent, and counts toward the same attempts.

On GitHub, the launch prompt includes the end of each failed job's log from the failed run under the job's name. The daemon strips timestamp prefixes and ANSI escape sequences, ends each log at its last `##[error]` line when one exists, and keeps fewer than 4,000 characters per job. When the daemon cannot fetch a log, it sends the prompt with only the run URL and logs a `read CI job logs` fault. Prompts on GitLab and Forgejo carry only the run URL, and `hc send` messages to a live agent carry only the run URL.

## A change that review triage sends back

When a classifier's result is `fix` and none holds the change, review triage sends it back (see [[triage review#Thresholds]]). The daemon gives it to an agent in the same way as a repair, by a message or a launch, with the classifiers that sent it back. It does so only when the head's CI passed. A failed workflow and failed lints on the head go first.

- **Once for each head:** an agent that disagrees with a rule comments and pushes nothing. The head is then left to the maintainer, with the condition `held_by_review_triage`.
- **Limit:** `[ci] max_repair_attempts` limits how often review triage sends one pull request back, over all its heads. After that, the issue has the condition `repair_attempts_used_up`. With `0`, the first one waits for the maintainer.
- **Apart from CI repairs:** neither count uses up the other.
- **No delay:** `repair_delay_minutes` does not apply.
- **Approval:** the maintainer's approval of the head stops it.

## A change that the operator sends back

The operator can [[Pull request control#A pull request that was sent back|send a held pull request back]] in the window. The daemon gives it to an agent in the same way, once for each time, and no attempt is counted. Failed lints and a failed workflow on the head go first. The filter, fork, and fingerprint rules below apply.

## A held head on GitLab

GitLab fails a head's pipeline when a commit status on that head fails, so a hold that the daemon posts turns the pipeline red after its jobs passed. When the newest finished pipeline failed, the daemon lists what failed it with `GET /projects/{id}/repository/commits/{sha}/statuses?pipeline_id={pipeline}`. The list has the pipeline's jobs and the commit statuses posted on it. The daemon reads the same list when the newest finished pipeline passed, because GitLab passes a pipeline whose cancelled job has `allow_failure`.

| What failed or was cancelled in the pipeline | State of the head's CI | Repair |
|---|---|---|
| Only `Review triage`, or `Review triage` and failed jobs with `allow_failure` | Passed. The issue has the condition `held_by_review_triage` | None, and no attempt is used |
| A cancelled job with `allow_failure`, and no failure other than `Review triage` and jobs with `allow_failure` | `cancelled`. The issue has the condition `ci_inconclusive`, and the merge waits for a pipeline that passes in full | None, because no job failed |
| A job or another status, with or without `Review triage` | Failed | Yes, by the rules above |
| Nothing in the list, such as when the CI configuration is not valid | Failed | Yes, by the rules above |

The finished runs that decide [[#When the delay starts|when the delay starts]] follow the same table, so a hold does not start the delay of a later failure. Reading them takes one request for each failed pipeline of the merge request. The search for a cancelled job adds one request per pass for each open merge request whose newest finished pipeline passed.

## When the delay starts

The delay counts from the first of the workflow's consecutive failures on the pull request, on whichever head it happened. A new head, such as a merge of `main`, does not start the delay again while the workflow keeps failing. The daemon reads the workflow's finished runs from the forge on each pass while a repair would otherwise wait.

- **A passing run on any head ends the streak.** The next failure starts a new delay. Runs are ordered by start time, so an old head's slow run that passes after a newer run failed does not end the streak. On GitHub, each attempt of a re-run counts as a run with its own times.
- **Cancelled, skipped, and unfinished runs** neither extend nor end the streak. An unfinished run on the current head holds the repair however old the streak is. GitLab and Forgejo report a cancelled run on the current head as a failure, and its delay counts from that run alone.
- **Runs the daemon cannot read:** the daemon logs a `read CI run history` fault, and the delay counts from the failure on the current head.
- **Long histories:** the daemon reads the newest 100 runs of the branch on GitHub, the newest 100 pipelines of the merge request on GitLab, and the newest 50 pull request runs of the repository on Forgejo. When the first failure is older than that page, the delay counts from the oldest failure on the page.
- **Failed lints:** the delay counts from the `Lints` status on the current head.

While only the delay holds a repair, the daemon logs one line per head, which `daemon_actions` records across restarts:

```text
2026-12-23T01:06:40-06:00 PR 539           CI repair: waits until 2026-12-23T01:11:12-06:00 (CI failing since 2026-12-23T00:51:12-06:00) [egregore]
```

## Which pull requests are repaired

[[Merge queue|Conflict hand-over]] follows the same rules. A pull request belongs to the issue whose fingerprint it carries, then to the issue its branch names, then to the issue its description closes. The pull request is in the filter in either of these cases:

- It carries the fingerprint that the ledger stores for its issue. The issue passed the [[Pickup filter]] when the daemon claimed it, so a later change to the issue's labels or assignee does not stop the repairs.
- Its issue is open and passes the [[Pickup filter]], at any stage. The daemon asks the tracker again on every pass, so removing the label that the filter requires stops the repairs.

The first repair of a pull request that a person opened gives the pull request a fingerprint of its own, as [[Fingerprints#Pull request fingerprints]] describes.

With a Linear tracker, the daemon reads the issue from the marker and the branch name only. A pull request that names its Linear issue only in the description belongs to no issue.

When the daemon removes a `pr-<number>` worktree after the pull request merges or closes, it keeps a local branch that a person made before the worktree opened. It deletes the branch when the daemon created it, or when its name starts with `egregore/`.

These pull requests get no message, no agent, and no worktree:

- A pull request that belongs to no open issue, or whose issue does not pass the filter. The condition is `outside_filter`.
- A pull request from a fork, because the daemon cannot push to its branch. The condition is `from_fork`.
- A pull request whose marker names a fingerprint the ledger does not hold for an issue, or that another open pull request carries too. The condition is `no_fingerprint`.

When the tracker does not answer, the daemon logs a `check issues against pickup` fault and the repair waits a pass with the condition `filter_unread`.

## Attempts

Both messages and launches count toward `[ci] max_repair_attempts` for that head SHA in SQLite. [[#A change that review triage sends back|Send-backs by review triage]] have a count of their own. A held message counts as no attempt. Once attempts run out, the daemon stops repairing that head.

While a repair waits, the [[Work state]] of the issue says why: `ci`, `ci_repair_delay`, `repair_attempts_used_up`, or what holds the hand-over.

## See also

- [[Harness slots]]
- [[Merge queue]]
- [[Daemon pass]]
- [[SQLite ledger]]
