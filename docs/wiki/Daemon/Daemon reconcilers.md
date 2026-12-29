---
summary: The reconcilers a daemon pass runs in order, and what each decides.
tags: [egregore/daemon]
---
# Daemon reconcilers

Each reconciler is a pure function over `WorldView` that returns idempotent `Intent` values. It calls no forge, tracker, launcher, or SQLite store directly. [[Daemon pass]] describes how the daemon reads the world and applies the intents.

A reconciler plans nothing for work that has to wait. The function that judges one issue returns the condition that holds it, and [[Work state]] reports the same condition. The reconcilers also divide slots between issues, so they do not call `state_of`.

A message to an agent goes out only once the agent has a [[Harness slots|slot]]. This holds for the request to continue, verdict handover, board mail, stall nudges to resting agents, stacked pull requests, branch-update notices, CI repair, conflict hand-over, and comment hand-over. The order below is the order free slots go in. The default reconcilers run in this order:

1. Claim release removes `egregore:implementation` and `egregore:in-progress` from closed GitLab issues, once per close event, and leaves `duplicate` in place. GitHub issues need no release, because closing an issue sets its status to Done. Linear issues track stages via workflow state replaced on close, so none need release.
2. Worktree cleanup removes clean, non-occupied worktrees whose pull requests merged or closed. It also removes the worktree of an issue an agent closed as [[Already-solved issues|already solved]] when the branch has no pull request, the worktree is clean, the branch has no commits beyond `origin/<default_branch>`, and the resolution happened in the issue's current claim episode. The episode check keeps a reopened and reclaimed issue's fresh worktree, which reuses the branch name. When the daemon cannot read the resolution or compare the branch, it logs the failure and keeps that worktree. The removal line says the issue was closed as already solved. After it closes the worktree's agent terminals and before it removes the worktree, the daemon runs the manifest's `[worktree] teardown_cmd` in the worktree, with its output in `egregore-teardown-<worktree>.log` in the repository's git directory. A teardown that fails, or runs past five minutes and is stopped, is logged with the last lines of its output, and the worktree is still removed. A removal that fails runs the teardown again on the next pass.
3. Resume stopped agents tells each agent with an open stop request to continue. It runs only in a pass, so Play starts it. These agents take free slots before any other work. See [[run#How Stop asks agents to stop]].
4. Verdict handover sends each open pull request's `Review triage` status to the idle or done agent carrying the pull request's [[Fingerprints|fingerprint]] when the status differs from the last one handed over for that head, and the executor records the handed-over verdict in SQLite. For a project whose review triage runs in the daemon, it sends the verdict stored in `egregore.db` instead. In CI, it ignores a status from an untrusted creator, as [[triage review]] describes. A hold on a head that came from updating an approved branch waits for the maintainer's fresh approval and goes to no agent, while a pass still does. A busy agent receives the message on a later pass, and a message for an idle agent waits for a slot on its harness. An agent in `error`, a pull request without a fingerprint, or a fingerprint no live agent carries receives none. The pass reads the status during observation, so a failed read is a source failure like any other and skips only that project's hand-over.
5. Board mail hands each servitor the answers, replies, and verdicts it has not heard. See [[Divining bridges#News for agents]].
6. Stall watch nudges an agent that stopped doing what its stage expects, and stops it when the nudge does not help. See [[Stall watch]].
7. Stacked pull requests records each factory pull request built on another open factory pull request's branch. When the pull request underneath merges, it moves the stacked pull request onto the merged pull request's base and tells the agent. When the pull request underneath closes unmerged, it only tells the agent. See [[Stacked pull requests]].
8. Issue return moves the stage of the open issue a pull request closes, found from a `Closes #N` keyword in its description or else its branch name. It handles three cases. Linear issues keep their workflow states, which already follow the pull request.
   - **Return:** when the pull request closes without merging and the issue is In progress or In review, issue return moves it back to Todo on GitHub. On GitLab it moves the issue to `egregore:implementation`, or keeps `egregore:triage` or `egregore:under-specified` when the issue carries one. Dispatch picks the issue up again. It skips an issue that a merged pull request in the same batch closes.
   - **Reclaim:** when a pull request whose close returned its issue reopens while the issue is still at the stage the return set and unclaimed, issue return moves the issue back to In progress, and dispatch launches no agent on the issue in that pass.
   - **Review:** on GitHub, when an open pull request closes an issue that is In progress, issue return moves the issue to In review. It skips an issue the same pass returned or reclaimed, so a reclaimed issue reaches In review on the next pass.

   Each return and reclaim happens once per close or reopen, across daemon restarts too.
9. Review judgement judges, for each project whose review triage runs in the daemon, the lowest-numbered pull request whose head is due, and posts each stored verdict that the forge does not show. A head is due when its CI passed and it has no verdict, or when the maintainer released its hold. See [[triage review#In the daemon]].
10. Merge queue merges the oldest passing pull request built on the default branch tip, or brings the tip into the oldest factory pull request behind it, and tells the agent once the updated head shows. See [[Merge queue|Merging, branch updates, and conflicts]].
11. Triage dispatch starts review triage once for each head whose CI concluded with no verdict, on a forge that cannot start it itself. It starts nothing for a project whose review triage runs in the daemon.
12. CI repair resumes agents on open pull requests whose CI or `Lints` failure has settled. See [[CI repair|Closed-loop CI repair]].
13. Lint holds puts each change that [[Decision-model lints|lints]] hold on the operator's board, once per head.
14. Conflict hand-over gives each factory pull request that conflicts with the default branch to its agent. See [[Merge queue|Merging, branch updates, and conflicts]].
15. Comment hand-over gives each new comment on a pull request or issue to the agent working on it. See [[Comment hand-over]]. It runs before spec handover so pull request work takes free slots first. It holds back comments on an issue whose spec has no verdict or awaits handover, so they reach the implementing agent that spec handover starts instead of waking the finished spec agent.
16. Spec handover asks for a verdict on each submitted spec, sends a denied spec back to a spec agent, and starts an implementing agent once the spec is approved. See [[Spec review gate]].
17. Stage guard reverts a ready move that anyone but the maintainer made on GitLab and Linear. See [[Forge and tracker contract#Stage]]. GitHub has no `Ready` stage, so it never acts there. It acts only on issues the tracker lists, so on Linear it reverts and comments on only issues that pass the `[tracker]` `project` and `assignee` filters.
18. Issue triage runs [[triage issue]] on GitHub for each Todo issue that the dispatch forecast would launch now, which means the issue is unclaimed, unblocked, in a green project, and within the free slots, in priority order. An issue that waits for a slot is not triaged, and a Todo issue is not triaged again on every pass. A failed triage moves the issue to Backlog with `egregore:under-specified`, and its slot goes to the next waiting issue in the same pass. The pass keeps offering slots until they are filled, no issue waits, or it has triaged ten issues. A triage error, such as a missing `TYPESAFE_API_KEY`, is logged and skipped, and GitHub dispatch waits.
19. Dispatch records red-branch pauses and routes ready, unblocked issues in green projects to `(harness, model, effort)`, launching agents and claiming issues (In progress on GitHub, `egregore:in-progress` on GitLab, or the Linear `claimed_state`). On GitHub, a Todo issue is dispatched only after issue triage passed it in the same pass. Dispatch skips an issue that has an open factory pull request (see [[Work state#Steps]]). In a project with `[spec] enabled = true`, the agent it launches is a spec agent.

    On Linear, the daemon picks up issues from the manifest's `team_key`. On every tracker, the [[Pickup filter]] narrows the unclaimed issues the daemon lists, and the daemon acts only on listed issues. Claimed issues stay listed whatever the filter says, so an issue someone else takes after an agent claimed it stays in the daemon's view and `egregore status`. A Linear `[pickup] project` that matches no Linear project, or more than one, fails the listing instead of leaving the queue empty. When the daemon claims a Linear issue, the update that moves it to the claimed state also assigns an unassigned issue to the account behind the daemon's Linear key, which is the maintainer under `identity = "operator"`. A claimed issue that already has an assignee keeps it, and a ready issue the daemon has not claimed stays as it is. Issues egregore issue creates on Linear, such as snags with `target = "tracker"`, join that project.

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
