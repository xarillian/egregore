---
summary: The eleven reconcilers a daemon pass runs in order, and what each decides.
tags: [egregore/daemon]
---
# Daemon reconcilers

Each reconciler is a pure function over `WorldView` that returns idempotent `Intent` values. It calls no forge, tracker, launcher, or SQLite store directly. [[Daemon pass]] describes how the daemon reads the world and applies the intents.

Every message to an agent, from verdict handover, stall nudges to resting agents, stacked pull requests, branch-update notices, CI repair, conflict hand-over, and comment hand-over, goes out only once the agent has a [[Harness slots|slot]], and the order below is the order free slots go in. Eleven default reconcilers run in order:

1. Claim release removes `egregore:implementation` and `egregore:in-progress` from closed issues, once per close event, and leaves `egregore:duplicate` in place. Linear issues track stages via workflow state replaced on close, so none need release.
2. Worktree cleanup removes clean, non-occupied worktrees whose pull requests merged or closed. It also removes the worktree of an issue an agent closed as [[Already-solved issues|already solved]] when the branch has no pull request, the worktree is clean, the branch has no commits beyond `origin/<default_branch>`, and the resolution happened in the issue's current claim episode. The episode check keeps a reopened and reclaimed issue's fresh worktree, which reuses the branch name. When the daemon cannot read the resolution or compare the branch, it logs the failure and keeps that worktree. The removal line says the issue was closed as already solved.
3. Stall watch nudges an agent that stopped doing what its stage expects, and stops it when the nudge does not help. See [[Stall watch]].
4. Stacked pull requests records each factory pull request built on another open factory pull request's branch. When the pull request underneath merges, it moves the stacked pull request onto the merged pull request's base and tells the agent. When the pull request underneath closes unmerged, it only tells the agent. See [[Stacked pull requests]].
5. Issue return moves the stage labels of the open issue a pull request closes, found from a `Closes #N` keyword in its description or else its branch name. When the pull request closes without merging, issue return removes `egregore:in-progress` and adds `egregore:implementation`, so dispatch picks the issue up again. It adds nothing when the issue also carries `egregore:triage` or `egregore:under-specified`, and it skips an issue that a merged pull request in the same batch closes. When a pull request whose close returned its issue reopens while the issue is still at `egregore:implementation`, issue return swaps the labels back, and dispatch launches no agent on the issue in that pass. Each move happens once per close or reopen, across daemon restarts too. Linear issues keep their workflow states, which already follow the pull request.
6. Merge queue merges the oldest passing pull request built on the default branch tip, or brings the tip into the oldest factory pull request behind it, and tells the agent once the updated head shows. See [[Merge queue|Merging, branch updates, and conflicts]].
7. CI repair resumes agents on open pull requests whose CI failure has settled. See [[CI repair|Closed-loop CI repair]].
8. Conflict hand-over gives each factory pull request that conflicts with the default branch to its agent. See [[Merge queue|Merging, branch updates, and conflicts]].
9. Comment hand-over gives each new comment on a pull request or issue to the agent working on it. See [[Comment hand-over]]. It runs before spec handover so pull request work takes free slots first. It holds back comments on an issue whose spec awaits handover, so they reach the implementing agent that spec handover starts instead of waking the finished spec agent.
10. Spec handover starts an implementing agent for each issue whose spec was submitted in its current claim episode. See [[Spec stage]].
11. Dispatch records red-branch pauses and routes ready, unblocked issues in green projects to `(harness, model, effort)`, launching agents and claiming issues (`egregore:in-progress` or the Linear `claimed_state`). In a project with `[spec] enabled = true`, the agent it launches is a spec agent.

    On Linear, the daemon picks up issues from the manifest's `team_key`. A `[tracker] project` narrows that to one Linear project, and `assignee = "viewer_or_null"` to issues assigned to the viewer or to nobody. Both filters apply to every stage the daemon lists, so an issue someone else takes after an agent claimed it drops out of the daemon's view and `egregore status`. A project that matches no Linear project, or more than one, fails the listing instead of leaving the queue empty. Issues egregore files on this tracker, such as snags with `target = "tracker"`, join the configured project.

## See also

- [[Daemon pass]]
- [[Harness slots]]
- [[Stall watch]]
- [[Merge queue]]
- [[CI repair]]
- [[Comment hand-over]]
- [[Stacked pull requests]]
- [[Spec stage]]
- [[Already-solved issues]]
