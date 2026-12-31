---
summary: The steps and conditions that say where an issue is, what it waits for, and who it waits on.
tags: [egregore/daemon]
---
# Work state

`state_of` and `work_states` (`daemon/work_state.rs`) compute one `WorkState` for each issue from a `WorldView`: a step and a list of conditions. Each pass and each `egregore status` computes the states again. Nothing decides work from a stored state.

The reconcilers and `state_of` judge a single issue with the same functions. A reconciler acts when the function returns no condition, and `state_of` reports the condition that it returns.

## Steps

The first rule that matches an issue gives its step.

| Order | Rule | Step |
|---|---|---|
| 1 | The tracker lists the issue, the operator did not [[Issue control\|remove it from the queue]], no one has claimed it, it has no open factory pull request, and issue triage did not find it outside the triage stage in this pass | `queued` |
| 2 | An open pull request belongs to the issue | `implementation` while the operator [[Pull request control\|sent it back]] and it is with its agent, otherwise `pull request` |
| 3 | The issue's pull request merged, no agent with its fingerprint is busy, and its claim waits for no spec | `merged` |
| 4 | A submitted spec has no implementing agent yet | `spec` when the spec is denied, otherwise `spec review` |
| 5 | A claimed issue has no spec yet in a project with the [[Spec stage]] | `spec` |
| 6 | The issue is claimed, and egregore dispatched it: the ledger holds its [[Fingerprints\|fingerprint]], a live agent is labelled with it, or its branch has a managed worktree | `implementation` |

An issue that matches no rule has no state. That includes an issue that a person claimed and that has no pull request, because no work of egregore's is due on it. It also includes an issue that left the triage stage after the pass listed it, until the next pass reads where it is. A pull request belongs to the issue whose stored [[Fingerprints|fingerprint]] it carries. Without a stored fingerprint, it belongs to the issue that its branch names, and then to the issue that its description closes. When several pull requests belong to one issue, the state follows the one that carries the issue's own fingerprint, then one whose branch has a managed worktree, then one that an agent may repair, and then the lowest number.

An issue can have an open pull request and a submitted spec that no implementing agent has taken over, for example when a person opens a pull request for an issue whose spec waits for a ruling. The issue is then at `pull request` and has the conditions of both. The spec hand-over goes on beside the pull request, and `egregore spec pending` still lists a spec that waits for a ruling. An agent at work on the pull request can hold the hand-over, and the issue keeps the condition of the ruling beside what that agent does.

A factory pull request carries a stored fingerprint, its branch has a managed worktree, or it needs a CI or conflict repair that an agent may take (see [[CI repair#Which pull requests are repaired]]). A pull request that a person opened and that needs no repair changes nothing, so its unclaimed issue stays queued. While one is open, dispatch launches no agent for its issue. Dispatch also launches nothing in a project whose open pull requests it cannot read, since one of them may already carry an issue. While it cannot read the worktrees, it counts every open pull request as a factory one.

A paused or stopped daemon stands by and acts on nothing, so each `WorkState` holds a second list of conditions for it, and `conditions_while` returns the list for the daemon's polling state. See [[#While the daemon stands by]].

A queued issue with no conditions is one that dispatch launches next. A merged issue has no conditions.

## Conditions

Each condition waits on the operator, the aeon, an agent, or egregore. The state lists conditions in that order. The name is the value in the `condition` column of the `waits` table.

| Name | Waits on | The issue has this condition when |
|---|---|---|
| `start_with_operator` | Operator | [[triage issue#Ask the operator\|Issue triage]] asked on the board whether to start it, and the operator has not answered |
| `spec_with_operator` | Operator | The operator must rule on its spec |
| `stalled_with_operator` | Operator | Its agent stalled as often as `max_session_stalls` allows, and the operator has not said how the work goes on (see [[Stall watch#Asking the operator]]) |
| `left_to_operator` | Operator | Its agent stalled, and the operator keeps the pull request or sent the issue back |
| `review_with_operator` | Operator | Its [[Adversarial review\|adversarial review]] cannot go on, and the operator has not said whether to skip it |
| `reviewer_awaits_operator` | Operator | The harness of its reviewer asks something that only a person can answer, such as whether to trust the copy |
| `question` | Operator or aeon | An agent on it asked a question that has no answer |
| `file_request` | Operator | An agent on it asked for a file change that has no ruling |
| `held_by_review_triage` | Operator | Review triage holds its pull request, or sent back a head that an agent already got |
| `held_by_lints` | Operator | The [[Decision-model lints\|lints]] hold its pull request, or could not judge it. While CI repeats on that head, `ci` shows beside it |
| `repair_attempts_used_up` | Operator | Its head is red, failed a lint, conflicts, or was sent back by review triage, and no attempts are left |
| `no_fingerprint` | Operator | Work needs an agent, and egregore knows no fingerprint for it, or its pull request's marker is refused |
| `outside_filter` | Operator | Its pull request needs a repair, and the issue does not pass the [[Pickup filter]] |
| `from_fork` | Operator | Its pull request needs a repair and comes from a fork |
| `checked_out_elsewhere` | Operator | Its branch is checked out in a directory without its fingerprint |
| `worktree_carries_other` | Operator | Its worktree carries the fingerprint of other work |
| `not_ready` | Operator | It is listed at a stage that dispatch does not pick up, or the operator added it and no pass has moved it to the triage stage |
| `under_specified` | Operator | It is listed, and issue triage found it under-specified |
| `starts_on_play` | Operator | The operator started it, and the daemon is paused or stopped |
| `paused_by_operator` | Operator | The operator paused it. It asks the operator for nothing, so the window shows it in no red |
| `held_by_operator` | Operator or egregore | The operator holds its pull request, and nothing else keeps it from merging. It waits on egregore while a release can still be undone |
| `untrusted_ready` | Operator | Someone other than the maintainer marked it ready |
| `awaits_reapproval` | Operator | Updating an approved branch produced a head that review triage holds or a lint fails |
| `merge_by_hand` | Operator | Its pull request passed, and `auto_merge` is off |
| `merge_blocked` | Operator | The forge blocks the merge |
| `ci_inconclusive` | Operator | CI ended with a result that is neither a pass nor a failure |
| `polling_paused` | Operator | The daemon is paused or stopped, and egregore would act on the issue if it polled |
| `agent_errored` | Aeon or operator | Its agent stopped on an error, or an errored agent carries the fingerprint that a launch or a spec hand-over needs |
| `barred_archon` | Operator | The [[Archons\|archon]] that owns the branch left the config, or `implement_in` no longer lists the project |
| `no_agent` | Aeon or operator | No agent runs it, and it has a claim with no pull request, or an unresolved thread no hand-over takes to an agent |
| `spec_with_aeon` | Aeon | The live aeon must rule on its spec |
| `no_live_aeon` | Aeon | Its spec waits for an aeon to start |
| `writing_spec` | Agent | An agent writes its spec |
| `implementing` | Agent | An agent implements it, or the operator [[Pull request control\|sent its pull request back]] |
| `reviewing_change` | Agent | Its [[Adversarial review\|adversarial review]] waits for a reviewer or runs |
| `fixing_ci` | Agent | An agent repairs its CI or a failed lint, or a repair is due |
| `approving` | egregore | The operator [[Pull request control\|approved]] its pull request, and the undo time runs or egregore posts the review |
| `answering_review` | Agent | It has an unresolved thread, a new comment, a busy agent on a held pull request, or a change that review triage sent back |
| `resolving_conflict` | Agent | An agent resolves its pull request's conflict with the default branch, or that repair is due |
| `fingerprint_live` | Agent | An agent that has not errored already carries its fingerprint |
| `open_blockers` | egregore | It has an open blocker |
| `starting` | egregore | The operator started it, and the undo time runs or the next pass starts it |
| `just_added` | egregore | The operator added it to the queue, and can still undo that |
| `filter_unread` | egregore | Its pull request needs a repair, and the tracker did not say whether the issue passes the [[Pickup filter]] |
| `default_branch_red` | egregore | The default branch is red, so nothing launches or merges |
| `project_full` | egregore | The project runs its `max_concurrent` |
| `no_free_slot` | egregore | No entry in the role's pool has a free slot |
| `at_memory_limit` | egregore | A new agent is due, and agents are at their [[Usage optimization#At the shared memory limit\|shared memory limit]] |
| `agent_without_slot` | egregore | Its resting agent has work to hear about and no [[Harness slots\|slot]] |
| `ci` | egregore | CI is unfinished, or a newer run of the failed workflow started |
| `review_triage` | egregore | CI passed, and review triage has no final verdict |
| `ci_repair_delay` | egregore | The workflow or the lints have been failing for less than `[ci] repair_delay_minutes` (see [[CI repair#When the delay starts]]) |
| `lints` | egregore | Its pull request needs a `Lints` status that is not posted yet |
| `stacked_on` | egregore | Its pull request targets another branch |
| `merge` | egregore | Nothing holds the merge, or the forge still computes mergeability |

The aeon takes `agent_errored` and `no_agent` while it is live, and the operator takes them otherwise. When an errored agent and a live one carry the fingerprint that a launch or a spec hand-over needs, the issue has `agent_errored` and not `fingerprint_live`.

Some conditions carry the time at which the wait ends. `ci_repair_delay` gives the time the repair starts. `starting`, `just_added`, `approving`, and `held_by_operator` give the end of the undo time while it runs. `no_free_slot` and `agent_without_slot` give the end of a cooldown, when a cooldown is all that holds every slot.

## What the operator chose

`UnchosenState` is the state of an issue before the operator's [[Issue control|choices]] about it, and `UnchosenState::under` applies them. `WorkViewer` reads the choices from `egregore.db` at each read, so a choice shows at once, without a pass.

- A start takes away the conditions that it skips. A blocker or a cooldown still shows.
- A pause leaves only the conditions that end without an agent, and adds `paused_by_operator`.
- A hold replaces `merge` with `held_by_operator`. The conditions that come before the merge stay.
- An approval of a held pull request replaces what waits for the operator with `approving`.
- A send-back moves the issue to `implementation` with `implementing`.

The last two are [[Pull request control|changes of the pull request]]. They show only while the pull request is held at the head that the operator saw. A change that was not applied, or was undone, changes nothing.

## While the daemon stands by

The state of a paused or stopped daemon's issue has the same step and the same holds. Where only a resume would start work, `polling_paused` replaces the condition that named that work, or is added to the list. The daemon would act on an issue when any of these is due:

- a launch, a claim, or a hand-over of an approved or denied spec
- a CI repair, a conflict repair, a branch update, or a merge
- a request for the aeon to review a spec that it has not been asked about
- a review triage judgement by the daemon, or a review triage dispatch, which starts the [[Decision-model lints|lints]] too
- a comment, a verdict, or board news for a resting agent
- the revert of a Ready marker from someone other than the maintainer, at every step
- the return of an issue whose pull request closed unmerged, or the reclaim of one that reopened
- a new base for a pull request stacked on a merged one, or the news of it for a resting agent
- the request to continue, for a resting agent that was asked to stop

An issue that the operator started has `starts_on_play` in place of `polling_paused`.

For the comments, the board news, and the last three, the work state asks the reconcilers of the [[Daemon pass]] what they would do, so the two cannot disagree.

An issue that something else holds, or whose agent works, does not have it. Putting a lint hold on the board only tells the operator of it, so a pull request that only the lints hold does not have `polling_paused`.

On Play, the daemon tells each agent with an open stop request to continue (see [[run#How Stop asks agents to stop]]). Once such an agent rests, and no other agent on its issue is mid-turn, `polling_paused` replaces `writing_spec`, `implementing`, `fixing_ci`, `answering_review`, and `resolving_conflict`. When no [[Harness slots|slot]] is free for the agent, `agent_without_slot` replaces them in every polling state. An agent that is still mid-turn keeps its condition.

## Where states appear

- **`waits` table:** after each pass, the daemon writes one row for each issue and condition. It writes no row for a condition that waits on an agent, because the `runs` table covers agents. It writes no row for `ci`, `review_triage`, `lints`, or `merge`, because the `pull_requests` table covers the pull request. It writes no row for `agent_without_slot`, because the held message has its own row, and none for `starting`, `just_added`, or `approving`, which end within a pass or two.
- **`issue_steps` and `step_changes` tables:** after each pass, the daemon records each issue's step and the party that its first condition waits on, and adds a row when the step differs from the last one. It skips a project whose issues, open or closed pull requests, or worktrees it could not read, since the step would be computed from part of them. It still records a merge of such a project when the pass read its open pull requests, because no later pass reads that merge. These tables are for metrics, and nothing reads them to decide work. See [[SQLite ledger]].
- **Mods:** each pass, and each observation of a paused or stopped daemon, publishes both lists of conditions to `WorkViewer` on `factory.sock`, which serves the list for the current polling state. A pause, a stop, or a resume therefore shows at the next read. `WorkViewer.item` also serves the `step_changes` of an issue, which head its history on [[Desktop window#The page of one issue]].
- **Inbox:** `WorkViewer.forOperator` serves the pull requests and issues in [[#What waits for the operator]].
- **Merged pull requests:** the `pull_requests` table keeps the title, page, and merge time of each pull request that an observation saw merge. `WorkViewer.merged` serves the newest. A row written before these columns existed has no merge time and is left out, and so is a pull request that opened and merged between two observations.
- **Other rows:** a held message has the condition `message_held`. A write that the daemon put off because the branch moved has the condition `branch_moved`.
- **`egregore status`:** the `In progress` section lists each issue past `queued` with its step and conditions. A paused or stopped daemon's issues show `polling_paused` there too. See [[status]].

## What waits for the operator

Each pass, and each observation of a paused or stopped daemon, also publishes the work that waits for the operator and is no thread on the board. The [[Desktop window#Inbox page|Inbox page]] lists it.

| Item | Listed while | Reasons it shows |
|---|---|---|
| A pull request | It is open, its CI passed, and review triage holds its head, egregore updated it after the operator approved it, or the operator [[Issue control\|holds]] it | The verdict in `egregore.db`, or the description of the `Review triage` status when triage runs in CI |
| An issue | The tracker marks it under-specified, issue triage sent it back, and no agent started it | The verdict in `egregore.db`, or a newer comment of triage in a project whose issue triage runs in CI |

- The daemon reads the issues from the [[graph|dependency graph]], because `list_open_issues` leaves out those in Backlog. When the graph cannot be read, the issues that it listed last stay.
- An issue that the spec agent or the stall watch sent back is left out, because issue triage found nothing wrong with it. So is an issue that triage passed after it had sent it back.
- An issue that the operator sent back in answer to triage's question is left out until triage judges it again and sends it back.
- An issue that triage left in place without a comment (`[triage] on_fail`) is left out when triage runs in CI, because nothing records what it found.
- A pull request that the operator approves or sends back leaves the list at once. See [[Pull request control]].
- The daemon asks the forge for the size of a pull request once for each head.
- Where issue triage runs in CI, the daemon asks the tracker for the comment on a marked issue once an hour, and shows the newer of the comment and the verdict in `egregore.db`. New reasons can therefore take an hour to show.
- The operator's pins and dismissals are in `egregore.db`. See [[divining#Reactions to work]].

## What `egregore status` leaves out

`egregore status` reads no comments, no closed pull requests, and no merge state. In its output, `answering_review` comes from threads and busy agents only, and `merged` comes from worktrees only.

A pull request from an outside contributor that is behind the default branch shows `merge`, although it waits for the contributor.

## See also

- [[Daemon pass]]
- [[Daemon reconcilers]]
- [[Issue control]]
- [[Pull request control]]
- [[Harness slots]]
- [[state]]
- [[status]]
