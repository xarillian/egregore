---
summary: What the aeon checks in a spec stored in egregore.db, how the spec is approved or denied before an implementing agent starts, and the self-review steps that implementing prompts carry.
tags: [egregore/aeon]
---
# Spec review gate

An implementing agent starts only after its spec is approved. A spec has no time limit: it waits until the aeon or the operator approves or denies it. The verdict is stored on the revision's row in the `divining` `specs` table.

- **Approval:** `[spec] approval` in the [[Project manifest]] sets who approves each spec:
  - `aeon` (default): the aeon approves it, or sends it to the operator.
  - `operator`: the daemon puts it on the board, and implementation starts when the operator approves it there. The aeon is not asked, and `egregore spec review` refuses the spec.
  - `both`: the aeon reviews it first. A spec that the aeon approves goes to the board, and implementation starts when the operator approves it too. When either of them refuses it, the new revision starts with the aeon. The aeon hears the operator's verdict and its reason.
- **Review request:** after `egregore spec submit` stores a spec, `SpecHandover` asks the live aeon for a verdict, once for each aeon session, unless `approval` is `operator`. An aeon that starts while a spec waits is asked too. When no aeon is live, the spec waits for one.
- **Design:** the aeon checks the spec against the design documents of the spec's own project: its `AGENTS.md` or `CLAUDE.md`, and the wiki or architecture notes they name. It never judges a spec by another project's documents. Where the documents say nothing, it goes by the project's existing code. It runs the spec commands in that project's checkout, and reads the documents and code there at the remote default branch, because the checkout can be behind or on another branch.
- **Coverage:** the spec covers everything the issue's purpose needs, including work that the acceptance criteria miss.
- **Additions:** a spec may go beyond the acceptance criteria when the issue's purpose or the project's design needs it. The spec names each addition and says why it is needed. The aeon turns down an addition that serves neither, or that the issue puts out of scope.
- **Approve:** when a spec passes every check, the aeon runs `egregore spec review <issue> --approve`, which accepts the stored revision. With `both`, the command puts the revision on the board instead.
- **Revise:** a spec fails when it contradicts a decision, drops an acceptance criterion, or fails a check above. The aeon corrects a failing spec with `egregore spec review <issue> --revise <file>`, which saves the file as a new revision and approves it as `--approve` does. The file holds the whole corrected spec, never review notes. Neither `--approve` nor `--revise` touches the issue description.
- **Deny:** when a failing spec needs rework that the aeon should not do itself, the aeon runs `egregore spec review <issue> --deny <reason>`. The command sends the reason to the spec agent, which submits a new revision. When that agent is gone, the daemon launches a new spec agent in the same worktree with the denied spec and the reason.
- **Send to the operator:** the aeon runs `egregore divine post --spec <issue> <why>` only when the choice is the operator's to make. That is so when the spec can work only by changing an acceptance criterion or a `## Decided` item, when it rests on a product choice that the issue and the design documents leave open, or when it needs something only the operator knows. An addition is not such a choice by itself. The spec then shows on the board as a `spec_draft`, and only the operator's verdict there settles that revision. The board refuses a verdict from the aeon. With `both`, the aeon posts a spec this way only when it passes every other check, because the operator's approval is then the only one. In the [[Daemon interface]], `y` approves it, `n` asks for a reason and denies it, and `e` opens it in `$EDITOR` and approves the edited revision, which the aeon does not review again.
- **Without an `[aeon]` table:** the daemon puts each submitted spec on the board for the operator, whatever `approval` says.
- **Withdrawal:** a spec that waits for the operator leaves the board when its issue closes or no longer passes the [[Pickup filter]], or when the daemon claims the issue again. The daemon resolves the thread and says why in its last reply. The spec gets no verdict, and the board refuses one that comes later. An open issue that lost its stage or its claim keeps its spec on the board, and so does every issue of a project whose issues the daemon cannot read. If the issue reopens under the same claim, the spec goes to its reviewer again.
- **What waits:** each waiting spec has a row in the `waits` table with the condition `spec_with_aeon`, `no_live_aeon`, or `spec_with_operator` (see [[Work state]]). `egregore spec pending` lists the waiting specs, their reviewers, and how long each has waited.
- **Self-review:** implementing prompts tell the agent to do the steps that `[review.passes]` lists for its harness, in order, on its branch's whole change against the default branch, and to fix what they find, before it opens the pull request. The steps apply with and without an aeon. With `[review] self = false`, or an empty list for the harness, the prompt has no self-review section. On Claude Code, an issue whose priority or label matches `[review] thorough_priorities` gets `/code-review xhigh` in place of the configured level. Without the key, the project's highest priority does.

## See also

- [[Aeon]]
- [[Spec stage]]
- [[spec submit]]
- [[divining]]
