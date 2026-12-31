---
summary: How Egregore reads GitHub, GitLab, Forgejo, and Linear, which identity agents use on each, and the issue stage model.
tags: [egregore/forge]
---
# Forge and tracker contract

Egregore reads forge and tracker state directly: GitHub, GitLab, or Forgejo for code, and GitHub, GitLab, Forgejo, or Linear for issues.

Every command that calls GitHub acts as the machine's `identity` (see [[Secrets]]). As the servitor, it uses the `egregore-servitor` App token from `[github_app]` (see [[token]]). As the operator, it takes the token from `GH_TOKEN`, then `GITHUB_TOKEN`, then the secrets file or keyring, then `gh auth token --hostname github.com`, and runs `gh` at most once per process. GitHub Actions workflows have no `[github_app]` and use the workflow's `GITHUB_TOKEN`.

## Agent identity

Agents, whether the daemon launched them or the maintainer started them, write to the forge and tracker as an identity of their own. A check on who applied a label or moved a state can then tell an agent from the maintainer.

| Tracker | Agent identity | Credentials |
|---|---|---|
| GitHub | The `egregore-servitor` GitHub App, which GitHub names `egregore-servitor[bot]` | `[github_app]` in `~/.config/egregore/config.toml` |
| GitLab | A project access token on Premium or self-managed GitLab, or a second user with the Developer role on GitLab.com Free | `GITLAB_TOKEN` |
| Linear | An OAuth app through client credentials. Linear records the changes as made by the app | `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` |

Linear client-credentials tokens last 30 days and come with no refresh token. The Linear adapter caches the token in `$XDG_CACHE_HOME/egregore/linear-app-token.json` and fetches a new one when Linear answers HTTP 401. As the servitor, Egregore uses `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET`. As the operator, it uses `LINEAR_API_KEY`. On a servitor machine, the `agent-identity` check in `egregore diagnose` fails when a Linear project still uses `LINEAR_API_KEY`.

## Workflow runs

The daemon and `egregore status` read the failed runs of the `Egregore` workflow (see [[Daemon log and console]]). On GitHub, they list `GET /repos/{owner}/{repo}/actions/workflows/egregore.yml/runs?status=failure&per_page=100` and keep the runs whose conclusion is `failure`. A repository without the workflow has no runs. For a run's first error line, the daemon lists `GET /repos/{owner}/{repo}/actions/runs/{run_id}/jobs`, reads the log of the first failed job from `GET /repos/{owner}/{repo}/actions/jobs/{job_id}/logs`, and takes the first line that starts with `Error:` once the timestamp and colour codes are removed.

GitHub links a pull request only to `pull_request_review` runs. `workflow_run` and `pull_request_target` runs carry the pull request's head in `head_sha`. `issues` runs carry no issue number, only the issue's title as `display_title`.

A project whose review triage runs in the daemon gets no line for a failed run.

The daemon judges the default branch by its newest run that passed, failed, or timed out. It passes over cancelled, skipped, and unfinished runs. A branch with no judged run on the page counts as green.

| Forge | Request | Runs that count as failed |
|---|---|---|
| GitHub | `GET /repos/{owner}/{repo}/actions/runs?branch={branch}&per_page=100`, of which only the `CI` workflow is judged | `failure`, `timed_out`, `startup_failure`, and `cancelled` when a job ran past its `timeout-minutes` |
| GitLab | `GET /projects/{id}/pipelines?ref={branch}&per_page=100` | `failed`, which includes a timeout |
| Forgejo | `GET /repos/{owner}/{repo}/actions/runs?ref={branch}&limit=50`, without the `Egregore` workflow | `failure`, which includes a timeout |

GitHub concludes a run as `cancelled` both when a newer push cancels it and when a job runs past its `timeout-minutes`. When a cancelled run is newer than the judged one, the daemon reads the annotations of its jobs with one GraphQL request. A cancelled job that "has exceeded the maximum execution time" means that the run timed out.

On a pull request's head, a cancelled run or job never counts as passed. GitLab and Forgejo report a cancelled run as a failure, and GitHub reports it as `cancelled`. GitHub and GitLab can pass a run although one of its jobs was cancelled, so Egregore reads the jobs of a passed run there and reports `cancelled`. Forgejo never passes such a run.

On a GitLab project with `[review] runs = "ci"`, triage runs in `.gitlab-ci.yml` pipelines, and Egregore does not read their jobs yet, so the GitLab adapter lists no failed triage runs.

## Review triage on each forge

`[review] runs` decides who judges a pull request (see [[triage review#Where it runs]]). The forges differ in what they can enforce:

| | GitHub | GitLab | Forgejo |
|---|---|---|---|
| Review workflow that means `"ci"` | `.github/workflows/egregore.yml` | A `.gitlab-ci.yml` that calls `egregore triage review` | `.forgejo/workflows/egregore.yml` |
| Who posts `Review triage` on `"daemon"` | The App, or the operator's token without an App | The owner of `GITLAB_TOKEN` | The owner of the daemon's Forgejo token |
| Verdict the merge queue reads on `"daemon"` | The one in `egregore.db` | The one in `egregore.db` | The one in `egregore.db` |
| The merge rule can name who posts the status | Yes, by app | Egregore sets no merge rule | No. Any account that can write statuses satisfies it |
| The token of an agent cannot post a status | With `identity = "servitor"` | No | No |

- A token that Egregore cannot narrow lets an agent post any status. The daemon still merges only on the verdict it stored. A person who merges by hand should read the verdict with `egregore status`.
- GitLab counts a failed commit status as a failed pipeline. A hold therefore fails the merge request's pipeline until the verdict changes. Egregore reads what failed the pipeline, and counts CI as passed when only the hold did (see [[CI repair#A held head on GitLab]]).
- Egregore reads only the project's own `.gitlab-ci.yml`. A project whose `include:` file runs review triage must set `[review] runs = "ci"`.

For the [[CI repair#When the delay starts|CI repair delay]], `finished_workflow_runs` lists the runs of one workflow that passed or failed on a pull request, on any head:

| Forge | Request | Runs kept |
|---|---|---|
| GitHub | `GET /repos/{owner}/{repo}/actions/runs?branch={head}&created=>={opened}&per_page=100`, after `GET /repos/{owner}/{repo}/pulls/{number}` for the opening time. `GET /repos/{owner}/{repo}/actions/runs/{run_id}/attempts/{attempt}` for each earlier attempt of a re-run | Those of the named workflow whose head repository is this one |
| GitLab | `GET /projects/{id}/merge_requests/{iid}/pipelines?per_page=100`, then what failed each failed pipeline (see [[CI repair#A held head on GitLab]]) | All, since a pipeline counts as the one workflow `CI` |
| Forgejo | `GET /repos/{owner}/{repo}/actions/runs?event=pull_request&limit=50` | Those whose payload names the pull request and whose workflow file is the one of the run that the head's CI state names: the newest failed run among each workflow's newest finished run, or else the newest cancelled one. A run has no start or end time, so its creation time stands for both |

## Approvals in the operator's name

`approve_pull_request` approves one head of a pull request with the login that the adapter holds. The daemon calls it with the operator's login, for a [[Pull request control|held pull request]] that they approve in the window. A head that moved gives `HeadMoved`, and nothing is approved.

| Forge | Request |
|---|---|
| GitHub | `POST /repos/{owner}/{repo}/pulls/{number}/reviews` with `commit_id` and the event `APPROVE` |
| GitLab | `POST /projects/{id}/merge_requests/{iid}/approve` with `sha`. Status 409 means that the head moved. GitLab refuses a second approval, so an approval of an earlier head is first taken back with `POST .../unapprove` |
| Forgejo | `POST /repos/{owner}/{repo}/pulls/{number}/reviews` with `commit_id` and the event `APPROVED` |

## GitHub's hourly GraphQL allowance

GitHub gives an App installation or user a number of GraphQL points each hour, and the daemon and every agent on that identity share them. While they are used up, a pass reads nothing. GitHub counts a query by the sizes it asks for (`first: 50`), not by what comes back, and a list inside a list multiplies. The adapter therefore asks for small pages of issues and pull requests, and follows their cursor to the end. It reads a list inside one of them, such as the comments of an issue, only up to the size that the query asks for.

To see what a query costs without paying for it, add `rateLimit(dryRun: true) { cost }` to it and send it with `gh api graphql`.

## Stage

Each issue has exactly one stage: `Triage`, `UnderSpecified`, `Ready`, `InProgress`, `InReview`, or `Closed`.

On GitHub, the stage is the issue's native status, the field GitHub shows on the issue (`status` and `setIssueStatus` in GraphQL). No GitHub Project is involved, and no `egregore:*` label carries a stage. The adapter matches statuses by name:

| GitHub status | Stage the adapter reads | Written for stage |
|---|---|---|
| Backlog, or the one that `[tracker] not_ready_state` names | None. The daemon never lists the issue | `UnderSpecified`, together with the `egregore:under-specified` label |
| Todo | `Triage` | `Triage` |
| In progress | `InProgress` | `InProgress` |
| In review | `InReview` | `InReview` |
| Done, Not planned, Duplicate | None. Only closed issues hold them, and the daemon lists open issues | `Closed` closes the issue, and GitHub sets Done itself |

GitHub has no status for `Ready`, and `set_stage(Ready)` returns a tracker error. An issue that passes triage stays in Todo, and the daemon claims it in the same pass (see [[Daemon reconcilers]]). GitHub records no actor or previous stage for a status change, so the adapter reports neither.

GitLab stores the stage as one of the mutually exclusive labels `egregore:triage`, `egregore:under-specified`, `egregore:implementation`, and `egregore:in-progress`, and stores `Closed` as the closed issue. Linear stores the stage as the workflow state that `[tracker]` names for it (see [[Project manifest]]). GitLab and Linear never write `InReview`, and `set_stage(InReview)` returns a tracker error on both. They report the stage together with the actor who last set it and the stage before it. GitLab reads both from `resource_label_events`, and Linear from the issue history.

On GitLab and Linear, a move to `Ready` stands only when the maintainer made it. The maintainer is `[tracker] maintainer`, which Linear requires, or the repository owner on GitLab when it is unset. When anyone else, the agent identity included, moves an issue to `Ready`, the daemon's stage guard moves the issue back to its previous stage on its next pass, or to `Triage` when the previous stage was not `UnderSpecified`, and comments with the actor's name and the reason. The guard skips an issue whose history names no actor for the move. The guard acts only on issues the tracker lists, so on Linear it reverts and comments on only issues that pass the `[tracker]` `project` and `assignee` filters. The maintainer skips issue triage on those trackers by moving the issue to `Ready`: applying `egregore:implementation` on GitLab, or moving the issue to the ready state on Linear.

`list_open_issues` lists every claimed issue, and only the unclaimed issues that pass the project's [[Queue filter]]. Each adapter sends the filter to the tracker rather than filtering locally.

`issues_passing_filter` takes a set of issues and returns those that are open and pass the filter, whatever their stage and without the filter's `status`. For an empty set, it does not call the tracker.

`count_passing_filter` returns how many open issues pass the filter, whatever their stage. Here the filter's `status` counts. `queue_choices` returns what the open issues offer a filter: how many there are, their labels, who opened them, and the statuses of the tracker, which are empty on GitLab and Forgejo. Both read every page, and both leave out the same closed issues, Linear's duplicates included. The Filter panel of the [[Desktop window#Home page|window]] asks for both, and no pass of the daemon does.

`list_open_pull_requests` says whether each pull request comes from a fork: `isCrossRepository` on GitHub, and different source and target projects or repositories on GitLab and Forgejo. A pull request whose head repository the forge does not name counts as one from a fork.

`pull_request_size` gives the lines a pull request adds and removes, for the Inbox:

| Forge | Request |
|---|---|
| GitHub | `GET /repos/{owner}/{repo}/pulls/{number}`: `additions` and `deletions` |
| Forgejo | `GET /repos/{owner}/{repo}/pulls/{number}/files`: the sum of `additions` and `deletions` of each file |
| GitLab | `GET /projects/{id}/merge_requests/{iid}/diffs`, whose lines the adapter counts. GitLab leaves the lines of a collapsed or too large file out, and then the size is unknown |

`under_specified_status` names the status that the [[graph|dependency graph]] gives an issue that triage sent back. `triage_feedback` reads the newest verdict that a comment on the issue states: that triage passed it, or who sent it back and why. It reads only comments by the account that asks. The daemon calls it on GitLab and Linear, where issue triage can run in CI and the machine then has no verdict. `egregore triage issue` in CI therefore has to post with the account that the daemon uses. On GitHub and Forgejo it returns nothing.

GitHub has no ready-move guard, because it has no `Ready` stage. Any issue in Todo can be triaged and picked up, whoever moved it there.

## See also

- [[Labels]]
- [[Native GitHub metadata]]
- [[Merge rule]]
- [[Project manifest]]
- [[token]]
