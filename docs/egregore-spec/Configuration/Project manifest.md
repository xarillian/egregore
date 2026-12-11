---
summary: Every key of .agents/egregore.toml, with defaults and allowed values.
tags: [egregore/configuration]
---
# Project manifest

Each managed repository provides `.agents/egregore.toml` alongside `.agents/guardrails`, `.agents/protected`, and `.agents/classifiers/{issues,review}/*.yml`, and optionally `.agents/lints/*.yml`.

```toml
default_branch = "master"
verify_cmd = ["cargo", "xtask"]

# Optional deterministic diff rules run from the trusted default branch during review triage.
# Expected stdout: one JSON object per line, {"reason": "...", "findings": ["..."]}.
review_rules_cmd = ["cargo", "xtask", "holds"]

# Optional fast check the `guard` hook runs before each agent edit.
guard_cmd = ["cargo", "xtask", "guard"]

[forge]
kind = "github" # "github" | "gitlab"
# When kind = "gitlab", host is optional and defaults to https://gitlab.com:
# host = "https://gitlab.example.com"

[tracker]
kind = "github" # "github" | "gitlab" | "linear"
# When kind = "linear":
# team_key = "ENG"
# triage_state = "Queued"       # offered for issue triage
# ready_state = "Agent Queue"   # passed triage, where the daemon picks issues up
# claimed_state = "In Progress" # an agent is working on it
# not_ready_state = "Todo"      # failed triage, with a comment saying why
# closed_state = "Done"         # completed or closed
# The five states must all differ.
# maintainer = "austin@example.com" # the maintainer's login, Linear email, or Linear name. Only the maintainer's moves to ready stand. Required when kind = "linear": without it, `egregore daemon run` refuses to start and `egregore diagnose` fails. Elsewhere it defaults to the repository owner.

[pickup]
# Required for `egregore daemon run`. Which unclaimed issues the daemon may list; see [[Pickup filter]].
assignee = ["@daemon", "@maintainer", "@none"] # the default
# labels = ["agent"]
# exclude_labels = ["blocked"]
# status = ["Todo"]
# project = "Factory"          # a Linear project name, or a GitHub Projects board as OWNER/NUMBER
# priority = ["p0", "p1"]
# creator = "alice"
# raw = 'milestone:"v2"'      # GitHub search qualifiers, GitLab query parameters, or a Linear IssueFilter as JSON
# unfiltered = true            # every issue the tracker lists, apart from assignee

[classifier]
# Naming a backend here beats the machine's [decision].default. Leaving it out lets the machine choose.
backend = "jev" # "jev" | "harness" | "local" | "none"
model = "jev-1.14.0"
# When backend = "harness":
# command = ["claude", "-p", "--output-format", "json"]
# samples = 3

[review]
max_diff_lines = 500 # 0 turns the size hold off; generated files and size_exclude paths do not count
# Optional. Paths whose lines max_diff_lines does not count. A list replaces the default, and [] counts every file.
# size_exclude = ["**/tests/", "crates/integration/", "**/*_test.rs", "**/tests.rs", "**/*.md"]
min_probability = 0.8
auto_merge = "squash" # how the daemon merges passing pull requests: "off" | "merge" | "squash" | "rebase"
# Optional. Slash commands an implementing agent runs, in order, before it opens a pull request, when the machine
# runs a demiurge. The demiurge checks that they ran.
passes = ["/simplify", "/code-review medium"]
# Optional. Priorities and labels whose issues get /code-review xhigh in place of the level passes names.
thorough_priorities = ["p0"]

[lint]
# Optional. Validated like [review].min_probability, defaulting to 0.8 whatever [review] says.
min_probability = 0.8
# Optional. Model that judges the lints when the project's own cannot be built or fails a call.
fallback = "none" # "none" (the default) | "local" (the machine's [decision].default)

[worktree]
shared_target_dir = true

[spec]
# Optional. When true, a spec agent writes a spec for each issue before an implementing agent starts.
enabled = false
# Optional. Where the spec goes: "issue" (a Spec section in the issue description, the default), "file" (a Markdown
# file only), or "both".
destination = "issue"
# Required when destination is "file" or "both". A relative path inside the project's main checkout. Files are named
# <YYYY-MM-DD>-<issue key>-<title slug>.md and left uncommitted.
dir = "docs/specs"
# Optional. Minutes the spec hand-over waits for the demiurge's review before it proceeds without one.
review_minutes = 15

[ci]
# Optional. Minutes a pull request's CI failure must age before the daemon hands it to an agent to repair.
repair_delay_minutes = 10
# Optional. CI repairs a pull request's head gets, and separately conflict hand-overs, before the maintainer takes over.
max_repair_attempts = 2

[triage]
# GitHub Actions environment in this repository that holds TYPESAFE_API_KEY.
# `egregore sync` writes it into the caller stub. Defaults to "Triage".
environment = "Triage"
# What a failing issue verdict does to the issue. Defaults to "move_and_comment".
#   "move_and_comment": move it back to the maintainer (GitHub Backlog, Linear not_ready_state, GitLab
#                       `egregore:under-specified`) and comment the reasons.
#   "move":             move it back and write the reasons to the daemon log only, with no comment.
#   "comment":          comment the reasons and leave its status where it is. On GitHub it also gains
#                       `egregore:under-specified`, which keeps the daemon from triaging it again until the label is removed.
#   "none":             change nothing on the issue: no move, no label, no comment. The verdict reaches the maintainer
#                       in the daemon log only. Nothing marks the issue as judged, so while it stays where triage found
#                       it, the daemon triages it again on later passes.
on_fail = "move_and_comment"

[snags]
# Where `egregore snag` files issues for snags met in this repository.
target = "tracker" # "tracker" (this repository's own tracker, the default) | "ledger" (local only) | "github" | "linear"
# When target = "github":
# repo = "owner/repo"
# When target = "linear" (project is optional and names a project by its Linear name):
# team_key = "ENG"
# project = "Tech Debt"

[agents.implementation]
# Optional, one table per role (spec, implementation, demiurge): what an agent in the role receives on top of the
# baseline. See [[Agent environments]] for every key.
# Paths are relative to the repository root. Paths on the machine go in the machine config's [agents.<role>].
skills = ["skills/truesight"]
# no_context = true # silences the warning a role with no table gets
```

`[tracker] project` and `[tracker] assignee` were removed. A manifest that sets either fails to load and names `[pickup] project` or `[pickup] assignee`.

A path under `[agents.<role>]` that starts with `~/` or `/` fails to load. The error names the path and its key. `egregore config migrate` moves the path to `[agents.<role>]` in the machine config.

## See also

- [[Agent environments]]
- [[Pickup filter]]
- [[Jev]]
- [[Project boundary]]
- [[Local decision models]]
- [[Decision-model lints]]
- [[Spec stage]]
- [[Self-repair loops]]
