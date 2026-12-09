---
summary: How the daemon merges passing pull requests, updates branches, and hands conflicts to agents.
tags: [egregore/workflows]
---
# Merge queue

The daemon merges passing pull requests itself, one step per project per pass. Only the daemon sees every open pull request in a project, so it can order them, and it checks that a head contains the default branch tip without relying on forge settings. Nothing merges while the daemon is off.

- **Candidates:** an open pull request is a merge candidate when it targets the default branch, its current head carries a `Review triage` status of `success` and passing CI (every workflow's latest run on the head passed and none is still running), and none of its review threads is unresolved. The daemon checks CI itself because `egregore:bypass` passes review triage without looking at CI, and the maintainer's token, which the daemon merges with, can bypass the ruleset's required checks. `[review] auto_merge` names the merge method, and `"off"` stops the daemon merging or updating anything in that project.
- **One step per pass:** the merge queue acts on the lowest-numbered candidate the forge reports as mergeable whose head already contains the default branch tip, or that is a factory pull request (its head branch has a managed worktree). A candidate whose mergeability the forge has not computed yet waits a pass, as do a conflicting one, an external one behind the tip, one the forge would refuse until the maintainer acts (a draft, or a GitLab merge request missing an approval), and one whose branch update to the current tip the forge has yet to apply. None of them holds back the rest. An update that never lands is tried again once the tip moves. While default-branch CI is red, the queue merges and updates nothing in that project.
- **Merge:** the daemon merges a candidate whose head contains the tip, naming the head SHA, so the forge refuses the merge when the branch moved after the pass read it. A refused merge waits for a later pass.
- **Branch update:** a factory candidate behind the tip gets the default branch brought in through the forge. GitHub's `update-branch` merges it in, guarded by `expected_head_sha`. GitLab rebases the merge request, which rewrites its branch. The candidate does not merge in that pass, since its new head needs CI and `Review triage` first. Once a later pass shows the new head, the daemon tells the implementing agent once, with `hc send`, naming the pull request and its old and new head SHA, and tells it how to pull before it pushes again: `git pull --no-rebase` after GitHub's merge, and `git pull --rebase` after GitLab's rebase, since merging a rewritten branch would duplicate every rebased commit. A busy agent hears on a later pass, and so does an idle agent whose harness has no [[Harness slots|slot]] to give. With no live agent, the daemon sends nothing.
- **Conflicts:** when the forge reports an open factory pull request on the default branch as conflicting (GitHub `mergeable` of `CONFLICTING`, GitLab `has_conflicts`), the daemon hands the conflict to the implementing agent the way [[CI repair]] hands over a failure: it messages an idle or done agent once it has a [[Harness slots|slot]], waits while the agent is busy or has none, and launches an agent in the existing checkout when none is alive. This holds whether or not the pull request is a merge candidate, and whatever `auto_merge` says. The message names the pull request, its branch, and the default branch and its tip SHA, and tells the agent to merge the default branch in, resolve the conflicts, run `verify_cmd`, and push without rebasing or force-pushing. Each hand-over counts toward `max_ci_repair_attempts` for that head SHA. The ledger counts hand-overs by their own effect keys, apart from CI repair attempts, so one does not use up the other.

The default branch tip is read, and heads compared with it, only when a candidate could merge or a pull request conflicts. GitLab discussions are read only for merge requests review triage passed, as part of listing open merge requests, so `egregore status` reads them too. It reads no tip and compares no heads. Each merge, branch update, refused merge or update, update notice, and conflict hand-over writes one daemon log line naming the project, the pull request, and the reason. The red-branch pause line says that dispatch, merges, and branch updates all wait.

## See also

- [[Merge rule]]
- [[CI repair]]
- [[Harness slots]]
- [[Stacked pull requests]]
- [[triage review]]
- [[Project manifest]]
