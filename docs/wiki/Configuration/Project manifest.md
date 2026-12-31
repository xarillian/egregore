---
summary: Every key of .agents/egregore.toml, with defaults and allowed values.
tags: [egregore/configuration]
---
# Project manifest

Each managed repository provides `.agents/egregore.toml` alongside `.agents/guardrails`, `.agents/protected`, and `.agents/classifiers/{issues,review}/*.yml`, and optionally `.agents/lints/*.yml` and `.agents/archons/*.toml`. Each file in `.agents/archons/` defines an [[Archons#Where an archon is defined|archon]], and `.agents/guardrails` must cover the folder.

A key the manifest leaves out comes from [[Machine config#Defaults for every project|the machine config's `[defaults]`]], and then from Egregore. Review triage in CI reads the manifest alone.

The [[Desktop window#The Config page|Config page of the window]] edits the manifest and the files beside it.

`[review] runs` names where review triage runs. See [[triage review#Where it runs]] for the value a project gets when its manifest leaves the key out.

```toml
# Defaults to the default branch of the repository on its forge.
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
# Where an issue that is not ready for an agent waits: a GitHub status, a GitLab label, or a Linear state.
# not_ready_state = "Backlog"   # the default on GitHub. GitLab: "egregore:under-specified". Linear: "Todo".
# When kind = "linear":
# team_key = "ENG"
# triage_state = "Queued"       # offered for issue triage
# ready_state = "Agent Queue"   # passed triage, where the daemon picks issues up
# claimed_state = "In Progress" # an agent is working on it
# closed_state = "Done"         # completed or closed
# The five states must all differ.
# maintainer = "austin@example.com" # the maintainer's login, Linear email, or Linear name. Only the maintainer's moves to ready stand. Required when kind = "linear": without it, `egregore daemon run` refuses to start and `egregore diagnose` fails. Elsewhere it defaults to the repository owner.

[queue]
# Required for `egregore daemon run`. Which unclaimed issues the daemon may list; see [[Queue filter]].
assignee = ["@daemon", "@maintainer", "@none"] # the default
# labels = ["agent"]
# exclude_labels = ["blocked"]
# status = ["Todo"]
# project = "Factory"          # a Linear project name, or a GitHub Projects board as OWNER/NUMBER
# priority = ["p0", "p1"]     # names from [labels] priority, or on Linear "Urgent", "High", "Medium", or "Low"
# creator = "alice"
# raw = 'milestone:"v2"'      # GitHub search qualifiers, GitLab query parameters, or a Linear IssueFilter as JSON
# unfiltered = true            # every issue the tracker lists, apart from assignee

[classifier]
# Naming a backend here beats the machine's [decision].default. Leaving it out lets the machine choose: its
# [defaults.classifier] backend, then its [decision].default.
backend = "jev" # "jev" | "harness" | "local" | "none"
model = "jev-1.14.0"
# When backend = "harness":
# command = ["claude", "-p", "--output-format", "json"]
# samples = 3

[review]
# Optional. Where review triage runs: in the "daemon" on this machine, or in a "ci" workflow of the repository. Without
# it, a project that has the review workflow uses "ci". Any other project uses the machine's default, then "daemon".
runs = "daemon"
max_diff_lines = 500 # 0 turns the size hold off; generated files and size_exclude paths do not count
# Optional. Paths whose lines max_diff_lines does not count. A list replaces the default, and [] counts every file.
# size_exclude = ["**/tests/", "crates/integration/", "**/*_test.rs", "**/tests.rs", "**/*.md"]
# Optional. What a review rule does with a change at each confidence, from the highest at_least down to 0. A rule file may
# have its own list, and the strictest result of all rules applies. The default is shown.
thresholds = [{ at_least = 0.8, result = "pass" }, { at_least = 0, result = "hold" }] # "pass" | "fix" | "hold"
auto_merge = "squash" # how the daemon merges passing pull requests: "off" | "merge" | "squash" | "rebase"
# Optional. Whether an implementing agent reviews its own change before it opens a pull request.
self = true
# Optional. Priorities and labels whose issues get /code-review xhigh in Claude Code, in place of the level its steps name.
# Defaults to the project's highest priority.
thorough_priorities = ["p0"]

# Optional. The self-review steps of each harness, in order: slash commands, or instructions in words. A harness you
# leave out keeps its default, and an empty list turns self-review off for that harness. An aeon checks the steps.
[review.passes]
claude = ["/simplify", "/code-review medium"]
antigravity = ["Remove duplicated and unneeded code from the change.", "Review the change for bugs."]
pi = ["Remove duplicated and unneeded code from the change.", "Review the change for bugs."]

[lint]
# Optional. What a lint does at each confidence, from the highest at_least down to 0. The default is shown.
thresholds = [{ at_least = 0.8, result = "pass" }, { at_least = 0, result = "fail" }] # "pass" | "warn" | "hold" | "fail"
# Optional. Paths no lint judges.
exclude = []
# Optional. Where lints run: "before" a pull request opens, in "ci", or "both".
run = "both"
# Optional. Model that judges the lints when the project's own cannot be built or fails a call.
fallback = "none" # "none" (the default) | "local" (the machine's [decision].default)

[worktree]
shared_target_dir = true
# Optional. Runs in an agent worktree before the daemon removes it, for example to stop the worktree's Docker Compose
# stack. It may run more than once for one worktree, and it should leave the worktree clean.
# teardown_cmd = ["docker", "compose", "down", "--volumes"]

[spec]
# Optional. When true, a spec agent stores a spec in egregore.db before an implementing agent starts.
enabled = false
# Optional. Retained for backwards compatibility with older configs; specs now live in egregore.db.
dir = ".agents/specs"
# Optional. Who approves each spec: "aeon", "operator", or "both" (the aeon first, then the operator). Without an [aeon]
# table in the machine config, the operator approves every spec.
approval = "aeon"

[adversarial_review]
# Optional. When true, another agent reviews each change before its pull request opens. The implementing agent decides
# which findings it acts on.
enabled = false
# Optional. The most reviews of one change. The reviews end earlier when one finds nothing.
reviews = 1
# Optional. Instructions for the reviewer, in order. A list replaces the default, which is shown.
steps = [
  "Assume that the change is wrong, and try to prove it.",
  "Look for bugs, acceptance criteria that it does not meet, missing tests, and security problems.",
  "Report each problem with its file, its line, and an example that fails.",
]
# Optional. What by = "random" picks from, as "<harness>:<model>". "<harness>:" stands for the harness's default_model.
random = ["claude:", "antigravity:"]
# Optional. Who reviews the changes from each harness: a harness, or "random". The defaults are shown.
claude = { by = "antigravity" } # model = "..." names the model that reviews
antigravity = { by = "claude" }
pi = { by = "claude" }

[ci]
# Optional. Minutes a pull request's CI failure must age before the daemon hands it to an agent to repair.
repair_delay_minutes = 10
# Optional. CI repairs a pull request's head gets, and separately conflict hand-overs, before the maintainer takes over.
# It also limits how often review triage sends one pull request back to an agent, over all its heads.
max_repair_attempts = 2

[triage]
# GitHub Actions environment in this repository that holds TYPESAFE_API_KEY.
# `egregore sync` writes it into the caller stub. Defaults to "Triage".
environment = "Triage"
# What a failing issue verdict does to the issue. Defaults to "move_and_comment".
#   "move_and_comment": move it to the backlog that `[tracker] not_ready_state` names and comment the reasons.
#   "move":             move it back and write the reasons to the daemon log only, with no comment.
#   "comment":          comment the reasons and leave its status where it is. On GitHub it also gains
#                       `egregore:under-specified`, which keeps the daemon from triaging it again until the label is removed.
#   "none":             change nothing on the issue: no move, no label, no comment. The verdict reaches the maintainer
#                       in the daemon log only. Nothing marks the issue as judged, so while it stays where triage found
#                       it, the daemon triages it again on later passes.
on_fail = "move_and_comment"
# Optional. What an issue rule does with an issue at each confidence, from the highest at_least down to 0. A rule file may
# have its own list, and the strictest result of all rules applies. The default is shown.
thresholds = [{ at_least = 0.8, result = "pass" }, { at_least = 0, result = "fail" }] # "pass" | "ask" | "fail"

[snags]
# Whether `egregore snag` files snags about this project as issues. Off by default: the ledger records them.
file_issues = true
# Where it files them.
target = "tracker" # "tracker" (this repository's own tracker, the default) | "ledger" (local only) | "github" | "linear"
# When target = "github":
# repo = "owner/repo"
# When target = "linear" (project is optional and names a project by its Linear name):
# team_key = "ENG"
# project = "Tech Debt"
# Optional. The priority of each kind of snag, by its name in the list of the place that the snag goes to. The defaults
# are the second and the third priority, or the last one of a shorter list. See [[Self-repair loops#Priority]].
# repair_priority = "p1"
# improvement_priority = "p2"

[labels]
# Optional. The project's priorities, highest first, in a list of any length. Refused when tracker.kind = "linear",
# where the project uses Linear's own. See [[Labels#Priorities]].
priority = ["p0", "p1", "p2", "p3"]
# Optional. Marks an issue that the default branch already solves.
duplicate = "duplicate"

[agents.implementation]
# Optional, one table per role (spec, implementation, aeon): what an agent in the role receives on top of the
# baseline. See [[Agent environments]] for every key.
# Paths are relative to the repository root. Paths on the machine go in the machine config's [agents.<role>].
skills = ["skills/truesight"]
# no_context = true # silences the warning a role with no table gets
```

`[tracker] project`, `[tracker] assignee`, and `[spec] destination` were removed. A manifest that sets `[tracker] project` or `[tracker] assignee` fails to load and names `[queue] project` or `[queue] assignee`. A manifest that sets `[spec] destination` fails to load and notes that specs live only in the issue's worktree. `egregore config migrate` rewrites each of them.

`[labels] priority_0` to `priority_3` were removed too. A manifest that sets one fails to load and names `[labels] priority`. So does a manifest on Linear that names `p0` to `p3` in `[queue] priority` or `[review] thorough_priorities`. `egregore config migrate` rewrites both.

A path under `[agents.<role>]` that starts with `~/` or `/` fails to load. The error names the path and its key. `egregore config migrate` moves the path to `[agents.<role>]` in the machine config.

## Keys

The first line of the manifest names its JSON Schema, which editors with Taplo or Tombi read for completion and validation:

```toml
#:schema https://raw.githubusercontent.com/xarillian/egregore/main/schemas/manifest.schema.json
```

`egregore config migrate --write` adds the line when it is missing. `egregore config explain <key>` prints one key's row below, and `egregore config schema manifest` prints the schema.

<!-- Generated from the schema by `cargo xtask schemas`. -->

| Key | Type | Default | Description |
|---|---|---|---|
| `adversarial_review` | table |  | The review of each change by another agent before its pull request opens. |
| `adversarial_review.antigravity` | table |  | Who reviews the changes from Antigravity. |
| `adversarial_review.antigravity.by` | string | `"claude"` | The harness that reviews, or `random` to pick one of `adversarial_review.random` for each review. Allowed: `claude`, `antigravity`, `pi`, `random`. |
| `adversarial_review.antigravity.model` | string |  | The model that reviews. Without it, the reviewing harness's `default_model`. Not allowed with `by = "random"`. |
| `adversarial_review.claude` | table |  | Who reviews the changes from Claude Code. |
| `adversarial_review.claude.by` | string | `"antigravity"` | The harness that reviews, or `random` to pick one of `adversarial_review.random` for each review. Allowed: `claude`, `antigravity`, `pi`, `random`. |
| `adversarial_review.claude.model` | string |  | The model that reviews. Without it, the reviewing harness's `default_model`. Not allowed with `by = "random"`. |
| `adversarial_review.enabled` | boolean | `false` | Has another agent review each change before its pull request opens. The implementing agent decides which findings it acts on. |
| `adversarial_review.pi` | table |  | Who reviews the changes from pi. |
| `adversarial_review.pi.by` | string | `"claude"` | The harness that reviews, or `random` to pick one of `adversarial_review.random` for each review. Allowed: `claude`, `antigravity`, `pi`, `random`. |
| `adversarial_review.pi.model` | string |  | The model that reviews. Without it, the reviewing harness's `default_model`. Not allowed with `by = "random"`. |
| `adversarial_review.random` | list of strings | `[]` | What `by = "random"` picks from for each review, each written `<harness>:<model>`. `<harness>:` stands for the harness's `default_model`. An empty list stands for the `default_model` of each harness with slots. |
| `adversarial_review.reviews` | integer | `1` | The most reviews of one change, at least 1. The reviews end earlier when one finds nothing. |
| `adversarial_review.steps` | list of strings | `["Assume that the change is wrong, and try to prove it.","Look for bugs, acceptance criteria that it does not meet, missing tests, and security problems.","Report each problem with its file, its line, and an example that fails."]` | Instructions for the reviewer, in order, whatever its harness. A list replaces the default. |
| `agents` | table of tables |  | What each agent role receives on top of the baseline. Paths are relative to the repository root. |
| `agents.<name>.antigravity` | table |  | Settings and hooks only Antigravity reads. |
| `agents.<name>.antigravity.hooks` | string |  | Hooks file merged into the user's Antigravity hooks. |
| `agents.<name>.antigravity.settings` | table | `{}` | Antigravity `config.json` settings, such as `plugins`, merged over the user's. |
| `agents.<name>.claude` | table |  | Settings only Claude Code reads. |
| `agents.<name>.claude.settings` | table | `{}` | Claude Code settings, such as `enabledPlugins`, merged over the baseline settings. |
| `agents.<name>.commands` | list of strings | `[]` | Slash command or prompt template files. |
| `agents.<name>.context_files` | list of strings | `[]` | Instruction files added to the agent's context. |
| `agents.<name>.exclude_skills` | list of strings | `[]` | Skills, or directories of them, taken back out of what `skills` gives. |
| `agents.<name>.mcp_servers` | table of tables |  | MCP servers the role receives, defined here by name, each a `command` or a `url`, over `user_mcp_servers`. |
| `agents.<name>.mcp_servers.<name>.command` | list of strings |  | Command that starts a stdio server. |
| `agents.<name>.mcp_servers.<name>.env` | table of strings |  | Environment variables for the `command`. |
| `agents.<name>.mcp_servers.<name>.headers` | table of strings |  | HTTP headers sent to the `url`. |
| `agents.<name>.mcp_servers.<name>.url` | string |  | URL of an HTTP server. |
| `agents.<name>.model_attribution` | boolean |  | Allows the agent's commits and pull request descriptions to carry model attribution, such as a `Co-Authored-By` trailer naming a model. Off by default. |
| `agents.<name>.no_context` | boolean | `false` | Silences the warning the daemon logs when a role gets the baseline alone. |
| `agents.<name>.pi` | table |  | Extensions only pi loads. |
| `agents.<name>.pi.extensions` | list of strings | `[]` | pi extensions loaded on top of the user's own packages. |
| `agents.<name>.skills` | list of strings | `[]` | Skill directories, each holding a `SKILL.md`, or directories whose subdirectories are skills. |
| `agents.<name>.user_mcp_servers` | list of strings | `[]` | Names of MCP servers from the harness's own setup that the role receives, signed in as the user is. |
| `ci` | table |  | When and how often the daemon hands a pull request to an agent for repair. |
| `ci.max_repair_attempts` | integer | `2` | CI repairs a pull request's head gets, and separately conflict hand-overs, before the maintainer takes over. Also limits how often review triage sends one pull request back, over all its heads. |
| `ci.repair_delay_minutes` | integer | `10` | Minutes a workflow must keep failing on a pull request, counted from its first failure in a row, before the daemon hands it to an agent to repair. |
| `classifier` | table |  | The classifier that triages issues and pull requests. |
| `classifier.backend` | string |  | Which classifier runs. Naming one beats the machine's `[decision] default`. Allowed: `jev`, `harness`, `none`, `local`. |
| `classifier.command` | list of strings |  | Harness command the `harness` backend runs. |
| `classifier.model` | string |  | Model the backend runs, such as a Jev version. |
| `classifier.samples` | integer | `3` | Votes the `harness` backend takes per question. |
| `default_branch` | string |  | Branch that pull requests target and agents branch from. Defaults to the default branch that the repository has on its forge. |
| `forge` | table |  | Where the repository and its pull requests live. |
| `forge.host` | string |  | GitLab or Forgejo host URL. For GitLab, defaults to `https://gitlab.com`. Forgejo requires one here or in `[tracker]`. |
| `forge.kind` | string | `"github"` | The forge. Allowed: `github`, `gitlab`, `forgejo`. |
| `graph` | table |  | What the dependency graph from `egregore graph` shows. |
| `graph.finished` | boolean | `false` | Lists every finished issue of the tracker project, not only those that block an open issue. Suits a project with an end, such as a Linear project, where finished issues show how far it has come. |
| `guard_cmd` | list of strings |  | Fast check the `guard` hook runs before each agent edit. |
| `labels` | table |  | The project's priorities, and the name of its duplicate label. |
| `labels.duplicate` | string |  | Label marking an issue the default branch already solves. Defaults to `duplicate`. |
| `labels.priority` | list of strings |  | The project's priorities, highest first, each the name of a label. Defaults to `p0`, `p1`, `p2`, and `p3`. A project on Linear uses Linear's `Urgent`, `High`, `Medium`, and `Low`, and may not set the key. |
| `lint` | table |  | How the decision model judges `.agents/lints/`. |
| `lint.backend` | string |  | Which classifier judges the lints. Without it, `[classifier]` judges them. Allowed: `jev`, `harness`, `none`, `local`. |
| `lint.command` | list of strings |  | Harness command the lints' `harness` backend runs. |
| `lint.exclude` | list of strings | `[]` | Path patterns, in `.agents/guardrails` syntax, that no lint judges. |
| `lint.fallback` | string | `"none"` | Model that judges the lints when their judge cannot be built or fails a call. Allowed: `none`, `local`. |
| `lint.model` | string |  | Model the lints' backend runs. |
| `lint.run` | string | `"both"` | Where lints run: `before` a pull request opens, in `ci`, or `both`. Allowed: `both`, `before`, `ci`. |
| `lint.samples` | integer |  | Votes the lints' `harness` backend takes per question. |
| `lint.thresholds` | list of tables | `[{"at_least":0.8,"result":"pass"},{"at_least":0.0,"result":"fail"}]` | What a lint does at each confidence, from the highest `at_least` down to 0. A lint file's `thresholds` replaces them. |
| `lint.thresholds[].at_least` | float |  | Lowest summed probability of a rule's passing choices that gets `result`, from 0 to 1. |
| `lint.thresholds[].result` | string |  | What a lint does with a change. Later variants are worse. Allowed: `pass`, `warn`, `hold`, `fail`. |
| `queue` | table |  | Which issues the daemon may pick up. `egregore daemon run` refuses a project without it. |
| `queue.assignee` | list of strings | `["@daemon","@maintainer","@none"]` | Assignees an issue may have: `@daemon` (the credentials' user), `@maintainer`, `@none`, or a login. |
| `queue.creator` | string |  | Login of the issue's author. |
| `queue.exclude_labels` | list of strings |  | Labels that keep an issue out. |
| `queue.labels` | list of strings |  | Labels an issue must all carry. |
| `queue.priority` | list of strings |  | Priorities an issue may have, by their names in `labels.priority`, such as `p0`. On Linear, `Urgent`, `High`, `Medium`, or `Low`. |
| `queue.project` | string |  | A Linear project name, or a GitHub Projects board as `OWNER/NUMBER`. |
| `queue.raw` | string |  | GitHub search qualifiers, GitLab query parameters, or a Linear IssueFilter as JSON. |
| `queue.status` | list of strings |  | Tracker statuses an issue may be in. |
| `queue.unfiltered` | boolean |  | Admits every issue the tracker lists, apart from `assignee`. |
| `review` | table |  | Review triage, merging, and the self-review of implementing agents. |
| `review.auto_merge` | string | `"off"` | How the daemon merges passing pull requests. Allowed: `off`, `merge`, `squash`, `rebase`. |
| `review.max_diff_lines` | integer | `500` | Code lines a change may add or remove before review triage holds it. Zero turns the size hold off. |
| `review.passes` | table |  | Self-review steps of each harness, in order. A step is a slash command or an instruction in words, and an empty list turns self-review off for that harness. |
| `review.passes.antigravity` | list of strings | `["Remove duplicated and unneeded code from the change.","Review the change for bugs."]` | Self-review steps of an agent on Antigravity. |
| `review.passes.claude` | list of strings | `["/simplify","/code-review medium"]` | Self-review steps of an agent on Claude Code. |
| `review.passes.pi` | list of strings | `["Remove duplicated and unneeded code from the change.","Review the change for bugs."]` | Self-review steps of an agent on pi. |
| `review.runs` | string | `"daemon"` | Where review triage runs: in the `daemon` on this machine, or in a `ci` workflow of the repository. A project that has the review workflow and does not set this key uses `ci`, whatever the machine's default is. Allowed: `daemon`, `ci`. |
| `review.self` | boolean | `true` | Whether an implementing agent reviews its own change before it opens a pull request. |
| `review.size_exclude` | list of strings | `["**/tests/","crates/integration/","**/*_test.rs","**/tests.rs","**/*.md"]` | Path patterns, in `.agents/guardrails` syntax, whose lines `max_diff_lines` does not count. A list replaces the default. |
| `review.thorough_priorities` | list of strings |  | Priorities and labels whose issues get `/code-review xhigh` in Claude Code, in place of the level that `passes.claude` names. Defaults to the project's highest priority. |
| `review.thresholds` | list of tables | `[{"at_least":0.8,"result":"pass"},{"at_least":0.0,"result":"hold"}]` | What a review rule does with a change at each confidence, from the highest `at_least` down to 0. A rule file's `thresholds` replaces them, and the strictest result of all rules applies. |
| `review.thresholds[].at_least` | float |  | Lowest summed probability of a rule's passing choices that gets `result`, from 0 to 1. |
| `review.thresholds[].result` | string |  | What review triage does with a change. Later variants are stricter. Allowed: `pass`, `fix`, `hold`. |
| `review_rules_cmd` | list of strings |  | Command that review triage runs from the default branch to find diff rules that hold a pull request. It prints one JSON object per line: `{"reason": "...", "findings": ["..."]}`. |
| `snags` | table |  | Where `egregore snag` files snags about this project, and at which priorities. |
| `snags.file_issues` | boolean | `false` | Files each snag that an agent reports as an issue. While it is off, egregore records snags on this computer only. |
| `snags.improvement_priority` | string |  | Priority of an `improvement` snag, by its name in the list of the place it goes to. Defaults to the third priority, or to the last one of a shorter list. |
| `snags.project` | string |  | Linear project, by name, that snags go to when `target` is `linear`. |
| `snags.repair_priority` | string |  | Priority of a `repair` snag, by its name in the list of the place it goes to. Defaults to the second priority, or to the last one of a shorter list. |
| `snags.repo` | string |  | GitHub repository, as `owner/repo`, that snags go to when `target` is `github`. |
| `snags.target` | string | `"tracker"` | Where snags go while `file_issues` is on. Allowed: `tracker`, `ledger`, `github`, `linear`. |
| `snags.team_key` | string |  | Linear team that snags go to when `target` is `linear`. |
| `spec` | table |  | The spec stage that runs before an implementing agent starts. |
| `spec.approval` | string | `"aeon"` | Who approves each spec before an implementing agent starts. Without an `[aeon]` table in the machine config, the operator approves every spec. Allowed: `aeon`, `operator`, `both`. |
| `spec.dir` | string | `".agents/specs"` | Relative directory in the issue's worktree that holds the spec file. Git ignores it. |
| `spec.enabled` | boolean | `false` | Runs a spec agent for each issue before an implementing agent starts. |
| `tracker` | table |  | Where the repository's issues live, and the Linear states. |
| `tracker.claimed_state` | string |  | Linear state of an issue an agent works on. For Linear, defaults to `In Progress`. |
| `tracker.closed_state` | string |  | Linear state of a completed or closed issue. For Linear, defaults to `Done`. |
| `tracker.host` | string |  | Forgejo host URL. Defaults to the `[forge]` host when unset. |
| `tracker.kind` | string | `"github"` | The tracker. Allowed: `github`, `gitlab`, `linear`, `forgejo`. |
| `tracker.maintainer` | string |  | The maintainer's login, Linear email, or Linear name. Only the maintainer's moves to ready stand. Linear requires it, and elsewhere it defaults to the repository owner. |
| `tracker.not_ready_state` | string |  | Where an issue that is not ready for an agent waits: a GitHub status, a GitLab label, or a Linear state. Defaults to `Backlog` on GitHub, `egregore:under-specified` on GitLab, and `Todo` on Linear. Forgejo does not read it. |
| `tracker.ready_state` | string |  | Linear state of issues that passed triage, where the daemon picks issues up. For Linear, defaults to `Agent Queue`. |
| `tracker.states` | table |  | The five Linear states as one table, in place of the `*_state` keys. |
| `tracker.states.claimed` | string |  | Linear state of an issue an agent works on. For Linear, defaults to `In Progress`. |
| `tracker.states.closed` | string |  | Linear state of a completed or closed issue. For Linear, defaults to `Done`. |
| `tracker.states.not_ready` | string |  | Linear state of an issue that failed triage. For Linear, defaults to `Todo`. |
| `tracker.states.ready` | string |  | Linear state of issues that passed triage. For Linear, defaults to `Agent Queue`. |
| `tracker.states.triage` | string |  | Linear state offered for issue triage. For Linear, defaults to `Queued`. |
| `tracker.team_key` | string |  | Linear team key, such as `ENG`. |
| `tracker.triage_state` | string |  | Linear state offered for issue triage. For Linear, defaults to `Queued`. |
| `triage` | table |  | The triage workflow and what a failed issue verdict does. |
| `triage.environment` | string | `"Triage"` | GitHub Actions environment that holds `TYPESAFE_API_KEY`. `egregore sync` writes it into the caller workflow. |
| `triage.on_fail` | string | `"move_and_comment"` | What a failing issue verdict does to the issue. Allowed: `move_and_comment`, `move`, `comment`, `none`. |
| `triage.thresholds` | list of tables | `[{"at_least":0.8,"result":"pass"},{"at_least":0.0,"result":"fail"}]` | What an issue rule does with an issue at each confidence, from the highest `at_least` down to 0. A rule file's `thresholds` replaces them, and the strictest result of all rules applies. |
| `triage.thresholds[].at_least` | float |  | Lowest summed probability of a rule's passing choices that gets `result`, from 0 to 1. |
| `triage.thresholds[].result` | string |  | What issue triage does with an issue. Later variants are stricter. Allowed: `pass`, `ask`, `fail`. |
| `verify_cmd` | list of strings | `[]` | Command an agent runs to verify its change before it stops. |
| `worktree` | table |  | How agent worktrees share build output, and what the daemon runs before it removes one. |
| `worktree.shared_target_dir` | boolean | `true` | Shares compiled dependencies between agent worktrees. Each worktree keeps the workspace's own crates to itself. |
| `worktree.teardown_cmd` | list of strings |  | Command the daemon runs in an agent worktree before it removes the worktree, such as one that stops the worktree's Docker Compose stack. A failure is logged and the worktree is still removed. |

<!-- End of the generated reference. -->

## See also

- [[Machine config]]

- [[Agent environments]]
- [[Queue filter]]
- [[Jev]]
- [[Project boundary]]
- [[Local decision models]]
- [[Decision-model lints]]
- [[Spec stage]]
- [[Self-repair loops]]
