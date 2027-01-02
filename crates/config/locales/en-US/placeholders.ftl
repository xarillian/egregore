### What egregore puts in place of each placeholder, for the operator. A placeholder has no text of its own here, because
### egregore works it out each time. `.meaning` describes it in a prompt, and the name of a template describes it there.
### A person's own placeholders are in the same format, in a `placeholders.ftl` next to their templates.

agent =
    .meaning = The label of the agent that asks, such as 42-ldthmrgp.

agent_marker =
    .meaning = The comment signature, and then a hidden tag that tells egregore which agent wrote the comment.

agent_wakes_per_day =
    .meaning = The number of times a day that other agents can wake the archon.

allowed_projects =
    .meaning = The projects that the archon can change, from its implement_in setting.

base =
    .meaning = The commit at which the change left the main branch.

branch =
    .meaning = The branch that the agent works on, such as egregore/issue-12.

by =
    .meaning = Who denied the spec.

comments =
    .meaning = The new comments, oldest first, as their authors wrote them.

commit =
    .meaning = The commit that the review covers.

context_limit =
    .meaning = The number of tokens at which the archon starts a new session.

cores =
    .meaning = The number of CPU cores that all agents on this computer share.

count =
    .meaning = The number of processes that stopped.

decisions =
    .meaning = The text of decisions_prompt.

default_branch =
    .meaning = The project's main branch, such as main.

default_tip =
    .meaning = The newest commit on the main branch.

description =
    .meaning = In an agent's first prompt, the text of the issue. In verdict_message, the reasons for the verdict.

earlier_agent =
    .meaning = The text of stalled_agent_section, which hands over from the stalled agent.

episode =
    .meaning = The number of the current claim. If an issue is reopened and claimed again, it gets a new number.

failed_job_logs =
    .meaning = The end of the log of each failed CI job. Empty if there are no logs.

failed_run =
    .meaning = The text of ci_repair_failed_run. Empty if the failed run has no URL.

failure =
    .meaning = The text of ci_repair_workflow_failure, ci_repair_lint_failure, ci_repair_sent_back, or ci_repair_operator_sent_back.

findings =
    .meaning = What each failed lint found, what review triage said about the change, or each finding of the adversarial review.

fingerprint =
    .snag = The ID that the ledger groups repeats of the snag by

head_ref =
    .meaning = The branch of the pull request.

head_sha =
    .meaning = The newest commit on the pull request's branch.

hypothesis =
    .snag = The suspected cause, marked as not verified

id =
    .meaning = The ID of the question, such as q-3.

inspect =
    .meaning = What the agent looks at first: the logs of the failed run, or the code that a lint or a rule names.

issue =
    .meaning = The issue number without #, for use in a command.

issue_arg =
    .meaning = The issue number without #, for use in a command.

issue_id =
    .meaning = The issue, such as #12, or OPS-7 in Linear.

kind =
    .snag = `repair` or `improvement`

last_seen =
    .meaning = The agent's last status message and the command that it was running. Empty if neither is known.

machine_cores =
    .meaning = The number of CPU cores that this computer has.

memory_gib =
    .meaning = The memory that all agents on this computer share, in GiB.

merge_commit_sha =
    .meaning = The commit that merged the pull request underneath.

model =
    .snag = The model of the reporting agent
    .comment-signature = The model of the agent that comments

new_base =
    .meaning = The branch that the stacked pull request now targets.

new_head_sha =
    .meaning = The newest commit on the branch after the update.

next_stall =
    .meaning = What egregore does if the session stalls again: it resumes the session, or it asks you.

next_step =
    .meaning = The step that the agent should take now. In nudge, it is the text of one of the other nudge prompts. After a review, it says whether another one follows. After self-review, it is how the change gets its pull request.

note =
    .meaning = What you wrote to the new agent when you answered. Empty if you wrote nothing.

number =
    .meaning = The number of the review within its change, starting at 1.

occurrences =
    .snag = How many times the ledger recorded the snag

old_head_sha =
    .meaning = The newest commit on the branch before the update.

open_pull_requests =
    .meaning = The number of pull requests that the archon can have open at the same time.

outcome =
    .meaning = How the review ended: without findings, skipped by you, or dropped in the settings.

own_scope =
    .meaning = The archon's own part of the CPU and memory. Empty if it has none.

passes =
    .meaning = The steps of self-review, as a list.

pr_number =
    .meaning = The number of the pull request, without #.

program =
    .meaning = The command that starts the agent's harness, such as claude.

program_with_model =
    .meaning = The command that starts the agent's harness with a chosen model and effort.

project =
    .meaning = The folder of the project.

projects =
    .meaning = Every project in Global, with its repository and folder.

pull =
    .meaning = The git command that updates the agent's copy of the branch. It rebases on GitLab and merges elsewhere.

pull_request_markers =
    .meaning = The text of pull_request_markers.

question =
    .meaning = The question that the agent asks.

questions =
    .meaning = The question and the possible answers of each rule or lint.

reason =
    .meaning = Why the spec was denied, or a sentence that says that no reason was given.

recorded_base =
    .meaning = The branch that the stacked pull request still targets.

repo =
    .meaning = The repository, such as xarillian/egregore.
    .snag = The project that the snag is about

report =
    .meaning = When and why the earlier agent stalled, and its last message.

reviewer =
    .meaning = The harness and model that reviewed the change, such as antigravity/gemini-pro.

role =
    .meaning = The kind of agent: spec agent, implementing agent, or CI repair agent.

run_url =
    .meaning = The link to the failed CI run.

spec =
    .meaning = The full text of the spec.

spec_landing =
    .meaning = The text of spec_landing, which says where egregore stores the spec.

spec_ref =
    .meaning = The ID of the stored spec.

stall =
    .meaning = What egregore saw when the agent stalled, such as idle 31m with no open pull request.

state =
    .meaning = The result of review triage, such as success or failure.

state_json =
    .meaning = The issue or the change that the judge reads, as JSON.

steps =
    .meaning = The instructions for the reviewer from the settings, as a list.

summary =
    .snag = What the reporting agent observed

target =
    .meaning = The pull request or issue that has the new comments.

target_url =
    .meaning = The link to the review triage run.

task =
    .meaning = What the agent is there for: to repair failed CI, or a change that review triage sent back.

title =
    .meaning = The title of the issue.

triage_run =
    .meaning = The text of verdict_triage_run. Empty if the verdict has no link.

underneath =
    .meaning = The number of the pull request that this one is stacked on.

watch_minutes =
    .meaning = The number of minutes between the aeon's checks.

why =
    .meaning = Why the agent needs an answer.

window_minutes =
    .meaning = The number of minutes before egregore stops the stalled agent.

work =
    .meaning = The issue or pull request that the agent works on. It can name both, such as pull request #12 and issue #86.
    .comment-signature = What the agent works on, such as `issue-12` or `pr-47`

workflow_name =
    .meaning = The name of the CI workflow that failed.

worktree =
    .meaning = The folder that holds the agent's copy of the project.
