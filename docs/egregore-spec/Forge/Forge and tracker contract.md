---
summary: How Egregore reads GitHub, GitLab, and Linear, which identity agents use on each, and the issue stage model.
tags: [egregore/forge]
---
# Forge and tracker contract

Egregore reads forge and tracker state directly: GitHub or GitLab for code, and GitHub, GitLab, or Linear for issues.

Every command that calls GitHub uses the `egregore-servitor` App token when the machine configuration has `[github_app]` (see [[token]]). Without it, a command takes its token from `GH_TOKEN`, then `GITHUB_TOKEN`, then `gh auth token --hostname github.com`, and runs `gh` at most once per process. GitHub Actions workflows have no `[github_app]` and use the workflow's `GITHUB_TOKEN`.

## Agent identity

Agents, whether the daemon launched them or the maintainer started them, write to the forge and tracker as an identity of their own. A check on who applied a label or moved a state can then tell an agent from the maintainer.

| Tracker | Agent identity | Credentials |
|---|---|---|
| GitHub | The `egregore-servitor` GitHub App, which GitHub names `egregore-servitor[bot]` | `[github_app]` in `~/.config/egregore/config.toml` |
| GitLab | A project access token on Premium or self-managed GitLab, or a second user with the Developer role on GitLab.com Free | `GITLAB_TOKEN` |
| Linear | An OAuth app through client credentials. Linear records the changes as made by the app | `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` |

Linear client-credentials tokens last 30 days and come with no refresh token. The Linear adapter caches the token in `$XDG_CACHE_HOME/egregore/linear-app-token.json` and fetches a new one when Linear answers HTTP 401. `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` take precedence over `LINEAR_API_KEY`. The `agent-identity` check in `egregore diagnose` fails when a Linear project still uses `LINEAR_API_KEY`.

## Workflow runs

The daemon and `egregore status` read the failed runs of the `Egregore` workflow (see [[Daemon log and console]]). On GitHub, they list `GET /repos/{owner}/{repo}/actions/workflows/egregore.yml/runs?status=failure&per_page=100` and keep the runs whose conclusion is `failure`. A repository without the workflow has no runs. For a run's first error line, the daemon lists `GET /repos/{owner}/{repo}/actions/runs/{run_id}/jobs`, reads the log of the first failed job from `GET /repos/{owner}/{repo}/actions/jobs/{job_id}/logs`, and takes the first line that starts with `Error:` once the timestamp and colour codes are removed.

GitHub links a pull request only to `pull_request_review` runs. `workflow_run` and `pull_request_target` runs carry the pull request's head in `head_sha`. `issues` runs carry no issue number, only the issue's title as `display_title`.

GitLab runs triage in `.gitlab-ci.yml` pipelines, and Egregore does not read their jobs yet, so the GitLab adapter lists no failed triage runs.

## Stage

Each issue has exactly one stage: `Triage`, `UnderSpecified`, `Ready`, `InProgress`, or `Closed`. GitHub and GitLab store the stage as one of the mutually exclusive labels `egregore:triage`, `egregore:under-specified`, `egregore:implementation`, and `egregore:in-progress`, and store `Closed` as the closed issue. Linear stores the stage as the workflow state that `[tracker]` names for it (see [[Project manifest]]). Every tracker reports the stage together with the actor who last set it and the stage before it. GitHub reads both from the issue's label events, GitLab from `resource_label_events`, and Linear from the issue history.

A move to `Ready` stands only when the maintainer made it, or when issue triage made it as `github-actions[bot]` on GitHub. The maintainer is `[tracker] maintainer` when set, or the repository owner. When anyone else, the agent identity included, moves an issue to `Ready`, egregore moves the issue back to its previous stage, or to `Triage` when the previous stage was not `UnderSpecified`, and comments with the actor's name and the reason. On GitHub, `egregore triage issue-label` makes the revert when the label event arrives. On every tracker, the daemon's stage guard makes it on its next pass. The guard skips an issue whose history names no actor for the move.

The maintainer skips issue triage by moving the issue to `Ready`. On GitHub and GitLab, the maintainer applies `egregore:implementation`. On Linear, the maintainer moves the issue to the ready state.

## See also

- [[Labels]]
- [[Native GitHub metadata]]
- [[Merge rule]]
- [[Project manifest]]
- [[token]]
