---
summary: How a spec stored in egregore.db is approved or denied before an implementing agent starts, and the self-review steps that implementing prompts carry.
tags: [egregore/aeon]
---
# Spec review gate

An implementing agent starts only after its spec is approved. A spec has no time limit: it waits until the aeon or the operator approves or denies it. The verdict is stored on the revision's row in the `divining` `specs` table.

- **Review request:** after `egregore spec submit` stores a spec, `SpecHandover` asks the live aeon for a verdict, once for each aeon session. An aeon that starts while a spec waits is asked too. When no aeon is live, the spec waits for one.
- **Approve:** `egregore spec review <issue> --approve` accepts the stored revision. `--revise <file>` saves the file as a new revision and approves it. Neither touches the issue description.
- **Deny:** `egregore spec review <issue> --deny <reason>` sends the reason to the spec agent, which submits a new revision. When that agent is gone, the daemon launches a new spec agent in the same worktree with the denied spec and the reason.
- **Send to the operator:** the aeon runs `egregore divine post --spec <issue> <why>`. The spec then shows on the board as a `spec_draft`, and only a verdict there settles that revision. In the [[Daemon interface]], `y` approves it, `n` asks for a reason and denies it, and `e` opens it in `$EDITOR` and approves the edited revision.
- **Without an `[aeon]` table:** the daemon puts each submitted spec on the board for the operator.
- **What waits:** each waiting spec has a row in the `waits` table with the condition `spec_with_aeon`, `no_live_aeon`, or `spec_with_operator` (see [[Work state]]). `egregore spec pending` lists the waiting specs, their reviewers, and how long each has waited.
- **Self-review:** implementing prompts tell the agent to do the steps that `[review.passes]` lists for its harness, in order, on its branch's whole change against the default branch, and to fix what they find, before it opens the pull request. The steps apply with and without an aeon. With `[review] self = false`, or an empty list for the harness, the prompt has no self-review section. On Claude Code, an issue whose priority or label matches `[review] thorough_priorities` gets `/code-review xhigh` in place of the configured level. Without the key, the project's highest priority does.

## See also

- [[Aeon]]
- [[Spec stage]]
- [[spec submit]]
- [[divining]]
