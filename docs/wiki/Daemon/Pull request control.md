---
summary: How the operator approves or sends back a held pull request in the window, and which login posts the approval.
tags: [egregore/daemon]
---
# Pull request control

The operator can approve a held pull request, or send it back to its agent, without opening the forge. The buttons are in the [[Desktop window]], and a mod calls `approvePullRequest` and `sendBackPullRequest`. Both work on every pull request that `workForOperator()` lists: one that review triage holds, one that waits for a new approval, and one that the operator [[Issue control|holds]]. See [[Work state#What waits for the operator]].

## The actions

| Action | Effect once the undo time ends |
|---|---|
| Approve | The daemon posts an approving review on the forge in the operator's name, for the head that the window showed. It also takes the operator's own hold off. The approval counts like one that was made on the forge, so [[triage review\|review triage]] passes the head and the pull request merges as any other. |
| Send back | An agent gets the pull request, and its issue is at `implementation` until the agent answers. See [[#A pull request that was sent back]] |

Both apply only after the undo time, `undo_secs` in the [[Machine config]]. Until then, nothing is on the forge. The pull request leaves the Inbox and Home at once, and Undo brings it back.

The daemon refuses a press, and says why, in these cases:

- The pull request no longer waits, or it has another head than the one that the window showed.
- **Approve:** egregore has no login of the operator, or not the right one. See [[#The operator's login]].
- **Send back:** no agent can take the pull request, such as one from a fork, one that does not pass the [[Pickup filter]], one whose agent stopped on an error, or one that the operator keeps after its agent stalled.

A pull request without an issue can be approved. It can be sent back only when an agent can take it by the rules in [[CI repair#Which pull requests are repaired]].

An approval counts from the moment that the daemon posts it. One that is dismissed on the forge afterwards still counts for that head, until a push.

## When a change is not applied

The daemon checks the head and the login again when the undo time ends. When a check fails or the forge refuses the review, nothing is approved, the hold stays, and the pull request is back in the Inbox. The undo bar gives the reason, with **Send again** and **Discard**. The daemon does not try again by itself, because the operator may have answered on the forge meanwhile. **Send again** posts no second review when the first one arrived.

A pull request has at most one change. A new action takes the place of one that waits. A normal stop applies every change that waits. After a crash, the next daemon marks what waited as not applied.

## The operator's login

An approval counts only when the maintainer makes it, so the daemon posts it with a login of the operator that no agent uses.

| Forge | Login |
|---|---|
| GitHub, with `identity = "servitor"` | The operator's `GH_TOKEN` or `gh` login |
| GitHub, with `identity = "operator"` | None. Agents use the operator's own login, so the window cannot approve there. **Remove the hold** in the **More** menu still takes off the operator's own hold |
| GitLab | `GITLAB_OPERATOR_TOKEN` |
| Forgejo | `FORGEJO_OPERATOR_TOKEN` |

The daemon asks the forge whose login it is. It refuses a login that is not the `maintainer` of the project's manifest, and one that agents use too. GitHub, and GitLab where the project forbids it, refuse an approval of one's own pull request.

Only the daemon reads the login. It is no credential of `broker.sock`, and no error, log line, or row of `egregore.db` holds it. See [[Secrets]].

## A pull request that was sent back

The daemon messages the agent of the pull request, puts the news in the mailbox of the [[Archons|archon]] that owns it, or launches an agent, as for a [[CI repair]]. This happens once for each time that the operator sends it back, and `max_repair_attempts` does not limit it. The message says at which head the operator sent it back and what review triage had said. The window takes no reason, so the agent first reads the reviews and comments on the pull request, and asks the operator when nothing says what to change.

The pull request is with its agent until one of these happens:

- The agent pushes a new head, which CI and review triage judge as usual.
- The agent rests without a push. The pull request then waits for the operator again. An agent that waits for an answer, or whose issue is paused, keeps it.
- The operator approves it on the forge.

## Who can use it

Only `factory.sock` hands out `PullRequestControl`, and no sandbox of a servitor or an archon mounts that socket. The aeon runs as the operator's user, so its prompt forbids both actions, and no command of the `egregore` CLI offers them.

The rules are in `crates/factory/rules/src/daemon/operator_send_back.rs`, the changes in `ports/pull_request_change.rs`, and the control in `crates/egregore/src/pull_request_control.rs`.

## See also

- [[Issue control]]
- [[Work state]]
- [[CI repair]]
- [[triage review]]
- [[Secrets]]
- [[Capabilities and IPC]]
