---
summary: The optional step where an agent on another harness reviews a change before its pull request opens, and the implementing agent decides which findings to act on.
tags: [egregore/workflows]
---
# Adversarial review

A project opts in with `[adversarial_review] enabled = true` in its manifest. A second agent, the reviewer, then reads each change before its pull request opens. The implementing agent answers every finding, and no finding blocks the pull request.

- **Change:** the work of one claim of an issue. A new claim of the same issue is a new change, with reviews of its own.
- **Review:** has a number within its change, starting at 1, and covers one commit.
- **Finding:** has an ID made of the review's number and its own, such as `1.2`.

## Flow

1. The implementing agent commits its work, runs `egregore review request`, and ends its turn, which frees its slot. The daemon stores a review for the current commit.
2. The next pass picks the reviewer, copies the commit, and launches the reviewer in the copy, labeled `egregore.stage=review`. The prompt holds the issue, the approved spec, the commit range, and the project's `steps`. It holds nothing from the implementing agent's conversation.
3. The reviewer runs `egregore review submit` and ends its turn. The next pass closes its terminal, removes the copy, and sends the report to the implementing agent once that agent has a [[Harness slots|slot]]. If no implementing agent is alive, a new one launches in the same worktree with the report in its prompt.
4. The implementing agent answers each finding with `egregore review answer`. The message with the report says whether another review is due.
5. `egregore pr open` works once the reviews have ended and every finding has an answer.

The reviews of a change have ended when its latest report has no findings, when it has as many reports as `reviews` allows, or when the operator skipped the review.

Only an implementing agent whose issue has no pull request can request a review. Later commits, CI repair, conflict repair, and comments on the pull request start none. Pull requests of archons and of people never enter the step. A pull request on another branch that names the issue does not end the review of the agent's change.

The daemon reads `enabled` and `reviews` from the manifest in the project's main checkout. An agent therefore cannot turn the step off by editing the manifest in its worktree.

The commands are in [[review]], and the reviewer's mounts are in [[Servitor sandbox#The sandbox of a reviewer]].

## Settings

The keys are under `[adversarial_review]` in the [[Project manifest]]. `[defaults.adversarial_review]` in the [[Machine config]] gives every project a default.

- **`<harness>.by`:** the harness that reviews the changes of `<harness>`, or `random`. A harness can review its own changes.
- **`<harness>.model`:** the model that reviews. A project that names another `by` than the machine config does not inherit the machine's `model`, because that model belongs to the other reviewer.
- **`random`:** the pairs that `by = "random"` picks from, each written `<harness>:<model>`. The first colon separates them, and `<harness>:` stands for the harness's `default_model`. An empty list stands for the `default_model` of each harness with slots.
- **`random` and `steps`:** a list in the manifest replaces the machine's whole list.

The reviewer runs at the `default_effort` of its harness. The `reviewer` role gets skills, instruction files, and MCP servers from `[agents.reviewer]` (see [[Agent environments]]).

## Choice of the reviewer

The author's harness is the one of the agent that requested the review. `choose_reviewer` is a pure function of the settings, the harnesses of the machine config, and the review's repository, issue, claim, and number. For `random`, it leaves out the pairs whose harness has no slots, and a hash of the review picks one of the rest. Every pass before the launch therefore makes the same choice, and a change to the settings applies to a review that has not started.

The `reviewer` role has no `[[role_slots]]` entry. A reviewer takes a slot of its harness and counts toward the project's `max_concurrent`. A cooldown of the harness or the model holds it, and so does the [[Usage optimization#At the shared memory limit|shared memory limit]].

## When a review cannot go on

The change waits, and the daemon asks the operator on the board. The implementing agent does not count as stalled meanwhile.

| Case | Options | Without an answer |
|---|---|---|
| The reviewer stalled, and the daemon stopped it (see [[Stall watch]]) | **Start a new reviewer**, **Skip the review** | The change waits |
| The reviewer's terminal closed without a report | The same | The change waits |
| The copy could not be made, or the reviewer did not start, in two passes in a row | The same | The change waits |
| The harness or the model is at its usage limit | **Wait for the reset**, **Skip the review** | The review starts or goes on after the reset |
| The harness has no slots by day or by night, or no table in the machine config. For `random`, no pair has a harness with slots | **Keep waiting**, **Skip the review** | The review starts once a reviewer has a harness with slots |

A reviewer can also stop at a question of its harness that only a person can answer. It keeps its terminal and its slot, the issue waits on the operator with the question as the reason, and the [[Stall watch]] leaves the reviewer alone. Claude Code asks whether to trust each repository it has not seen, and every copy is a new repository. A Claude Code reviewer therefore stops at that question in each review.

A harness whose slots are all in use, or that has none at this hour, is an ordinary wait. The issue then has the condition `no_free_slot`, and the daemon asks nothing.

- Only **Skip the review** skips. An answer in other words counts as the first option.
- A review has at most one open question. If the case changes, the daemon withdraws the question before it posts the next one. After the first option, it asks about the same case again only once another reviewer started.
- The daemon withdraws a question when its case ends or when the change no longer needs the review, and gives the reason on the thread.
- A skip covers the current review and every later one of the change. The daemon closes the reviewer, removes the copy, and tells the implementing agent to open its pull request. The findings of earlier reviews still need their answers.
- A project that turns the step off during a review ends it in the same way.

## Pause and stop

| Action | Running review | Rest of the step |
|---|---|---|
| [[Issue control\|Pause]] on the issue | The reviewer is asked to stop after its current step. It keeps its terminal and its copy | No reviewer starts, no report is sent, and no question is posted. What an agent files is stored |
| Resume on the issue | The reviewer goes on in its session once it has a slot. If its terminal is gone, a new reviewer starts for the same commit | What waited goes on |
| [[run\|Pause]] on the daemon | The reviewer works on, and its report is stored | Nothing starts or is sent until Play |
| Stop on the daemon | The reviewer is asked to stop once, like every working agent | Nothing starts or is sent until Play, which tells the reviewer to continue |

No pause or stop uses up a review, and none counts as a stall.

## The pull request

`egregore pr open` asks the daemon for the state of the change. While the reviews are open, it refuses and names what is missing. Otherwise it adds an `## Adversarial review` section to the body, after the checks of the body, when one of these applies:

- The implementing agent declined a finding. The section gives its ID, its title, the harness and model that found it, and the reason.
- The operator skipped a review. The section says so, and names the last commit that another agent reviewed, if there is one.

## Where the operator sees it

- The issue stays at the step `implementation`. It has the condition `reviewing_change` while a review waits or runs, `review_with_operator` while a question is open, and `reviewer_awaits_operator` while the reviewer's harness asks a person something (see [[Work state]]).
- `egregore status` lists the reviewer with its harness and model.
- `egregore diagnose` warns when the step is on and a harness that implements issues has a reviewer without slots.
- The settings page of the [[Desktop window]] has a page **Adversarial review**, and the chart on its Workflow page has a box for the step.

## See also

- [[review]]
- [[Servitor sandbox]]
- [[Harness slots]]
- [[Stall watch]]
- [[Spec stage]]
- [[file and open]]
- [[SQLite ledger]]
