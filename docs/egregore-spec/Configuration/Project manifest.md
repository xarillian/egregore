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
# Optional. Runs in an agent worktree before the daemon removes it, for example to stop the worktree's Docker Compose
# stack. It may run more than once for one worktree, and it should leave the worktree clean.
# teardown_cmd = ["docker", "compose", "down", "--volumes"]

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

## Keys

The first line of the manifest names its JSON Schema, which editors with Taplo or Tombi read for completion and validation:

```toml
#:schema https://raw.githubusercontent.com/xarillian/egregore/main/schemas/manifest.schema.json
```

`egregore config migrate --write` adds the line when it is missing. `egregore config explain <key>` prints one key's row below, and `egregore config schema manifest` prints the schema.

<!-- Generated from the schema by `EGREGORE_BLESS=1 cargo test -p egregore-domain schema`. -->

| Key | Type | Default | Description |
|---|---|---|---|
| `agents` | table |  | What each agent role receives on top of the baseline. Paths are relative to the repository root. |
| `agents.demiurge` | table |  | What one role receives on top of the baseline. |
| `agents.demiurge.antigravity` | table |  | Settings and hooks only Antigravity reads. |
| `agents.demiurge.antigravity.hooks` | string |  | Hooks file merged into the user's Antigravity hooks. |
| `agents.demiurge.antigravity.settings` | table | `{}` | Antigravity `config.json` settings, such as `plugins`, merged over the user's. |
| `agents.demiurge.claude` | table |  | Settings only Claude Code reads. |
| `agents.demiurge.claude.settings` | table | `{}` | Claude Code settings, such as `enabledPlugins`, merged over the baseline settings. |
| `agents.demiurge.commands` | list of strings | `[]` | Slash command or prompt template files. |
| `agents.demiurge.context_files` | list of strings | `[]` | Instruction files added to the agent's context. |
| `agents.demiurge.exclude_skills` | list of strings | `[]` | Skills, or directories of them, taken back out of what `skills` gives. |
| `agents.demiurge.mcp_servers` | table of tables |  | MCP servers the role receives, defined here by name, each a `command` or a `url`. A definition replaces the server of the same name that `user_mcp_servers` names. |
| `agents.demiurge.mcp_servers.<name>.command` | list of strings |  | Command that starts a stdio server. |
| `agents.demiurge.mcp_servers.<name>.env` | table of strings |  | Environment variables for the `command`. |
| `agents.demiurge.mcp_servers.<name>.headers` | table of strings |  | HTTP headers sent to the `url`. |
| `agents.demiurge.mcp_servers.<name>.url` | string |  | URL of an HTTP server. |
| `agents.demiurge.no_context` | boolean | `false` | Silences the warning the daemon logs when a role gets the baseline alone. |
| `agents.demiurge.pi` | table |  | Extensions only pi loads. |
| `agents.demiurge.pi.extensions` | list of strings | `[]` | pi extensions loaded on top of the user's own packages. |
| `agents.demiurge.skills` | list of strings | `[]` | Skill directories, each holding a `SKILL.md`, or directories whose subdirectories are skills. |
| `agents.demiurge.user_mcp_servers` | list of strings | `[]` | Names of MCP servers from the harness's own setup that the role receives, signed in as the user is. |
| `agents.implementation` | table |  | What one role receives on top of the baseline. |
| `agents.implementation.antigravity` | table |  | Settings and hooks only Antigravity reads. |
| `agents.implementation.antigravity.hooks` | string |  | Hooks file merged into the user's Antigravity hooks. |
| `agents.implementation.antigravity.settings` | table | `{}` | Antigravity `config.json` settings, such as `plugins`, merged over the user's. |
| `agents.implementation.claude` | table |  | Settings only Claude Code reads. |
| `agents.implementation.claude.settings` | table | `{}` | Claude Code settings, such as `enabledPlugins`, merged over the baseline settings. |
| `agents.implementation.commands` | list of strings | `[]` | Slash command or prompt template files. |
| `agents.implementation.context_files` | list of strings | `[]` | Instruction files added to the agent's context. |
| `agents.implementation.exclude_skills` | list of strings | `[]` | Skills, or directories of them, taken back out of what `skills` gives. |
| `agents.implementation.mcp_servers` | table of tables |  | MCP servers the role receives, defined here by name, each a `command` or a `url`. A definition replaces the server of the same name that `user_mcp_servers` names. |
| `agents.implementation.mcp_servers.<name>.command` | list of strings |  | Command that starts a stdio server. |
| `agents.implementation.mcp_servers.<name>.env` | table of strings |  | Environment variables for the `command`. |
| `agents.implementation.mcp_servers.<name>.headers` | table of strings |  | HTTP headers sent to the `url`. |
| `agents.implementation.mcp_servers.<name>.url` | string |  | URL of an HTTP server. |
| `agents.implementation.no_context` | boolean | `false` | Silences the warning the daemon logs when a role gets the baseline alone. |
| `agents.implementation.pi` | table |  | Extensions only pi loads. |
| `agents.implementation.pi.extensions` | list of strings | `[]` | pi extensions loaded on top of the user's own packages. |
| `agents.implementation.skills` | list of strings | `[]` | Skill directories, each holding a `SKILL.md`, or directories whose subdirectories are skills. |
| `agents.implementation.user_mcp_servers` | list of strings | `[]` | Names of MCP servers from the harness's own setup that the role receives, signed in as the user is. |
| `agents.spec` | table |  | What one role receives on top of the baseline. |
| `agents.spec.antigravity` | table |  | Settings and hooks only Antigravity reads. |
| `agents.spec.antigravity.hooks` | string |  | Hooks file merged into the user's Antigravity hooks. |
| `agents.spec.antigravity.settings` | table | `{}` | Antigravity `config.json` settings, such as `plugins`, merged over the user's. |
| `agents.spec.claude` | table |  | Settings only Claude Code reads. |
| `agents.spec.claude.settings` | table | `{}` | Claude Code settings, such as `enabledPlugins`, merged over the baseline settings. |
| `agents.spec.commands` | list of strings | `[]` | Slash command or prompt template files. |
| `agents.spec.context_files` | list of strings | `[]` | Instruction files added to the agent's context. |
| `agents.spec.exclude_skills` | list of strings | `[]` | Skills, or directories of them, taken back out of what `skills` gives. |
| `agents.spec.mcp_servers` | table of tables |  | MCP servers the role receives, defined here by name, each a `command` or a `url`. A definition replaces the server of the same name that `user_mcp_servers` names. |
| `agents.spec.mcp_servers.<name>.command` | list of strings |  | Command that starts a stdio server. |
| `agents.spec.mcp_servers.<name>.env` | table of strings |  | Environment variables for the `command`. |
| `agents.spec.mcp_servers.<name>.headers` | table of strings |  | HTTP headers sent to the `url`. |
| `agents.spec.mcp_servers.<name>.url` | string |  | URL of an HTTP server. |
| `agents.spec.no_context` | boolean | `false` | Silences the warning the daemon logs when a role gets the baseline alone. |
| `agents.spec.pi` | table |  | Extensions only pi loads. |
| `agents.spec.pi.extensions` | list of strings | `[]` | pi extensions loaded on top of the user's own packages. |
| `agents.spec.skills` | list of strings | `[]` | Skill directories, each holding a `SKILL.md`, or directories whose subdirectories are skills. |
| `agents.spec.user_mcp_servers` | list of strings | `[]` | Names of MCP servers from the harness's own setup that the role receives, signed in as the user is. |
| `ci` | table |  | When and how often the daemon repairs failed CI. |
| `ci.max_repair_attempts` | integer | `2` | CI repairs a pull request's head gets, and separately conflict hand-overs, before the maintainer takes over. |
| `ci.repair_delay_minutes` | integer | `10` | Minutes a pull request's CI failure must age before the daemon hands it to an agent to repair. |
| `classifier` | table |  | The classifier that triages issues and pull requests. |
| `classifier.backend` | string |  | Which classifier runs. Naming one beats the machine's `[decision] default`. Allowed: `jev`, `harness`, `none`, `local`. |
| `classifier.command` | list of strings |  | Harness command the `harness` backend runs. |
| `classifier.model` | string |  | Model the backend runs, such as a Jev version. |
| `classifier.samples` | integer | `3` | Votes the `harness` backend takes per question. |
| `default_branch` | string | `"main"` | Branch that pull requests target and agents branch from. |
| `forge` | table |  | Where the repository and its pull requests live. |
| `forge.host` | string |  | GitLab or Forgejo host URL. For GitLab, defaults to `https://gitlab.com`. Forgejo requires one here or in `[tracker]`. |
| `forge.kind` | string | `"github"` | The forge. Allowed: `github`, `gitlab`, `forgejo`. |
| `graph` | table |  | What the dependency graph from `egregore graph` shows. |
| `graph.finished` | boolean | `false` | Lists every finished issue of the tracker project, not only those that block an open issue. Suits a project with an end, such as a Linear project, where finished issues show how far it has come. |
| `guard_cmd` | list of strings |  | Fast check the `guard` hook runs before each agent edit. |
| `labels` | table |  | The names the project gives the priority and duplicate labels. |
| `labels.duplicate` | string |  | Label marking an issue the default branch already solves. Defaults to `duplicate`. |
| `labels.priority_0` | string |  | Label for the highest priority. Defaults to `p0`. |
| `labels.priority_1` | string |  | Label for the second priority. Defaults to `p1`. |
| `labels.priority_2` | string |  | Label for the third priority. Defaults to `p2`. |
| `labels.priority_3` | string |  | Label for the lowest priority. Defaults to `p3`. |
| `lint` | table |  | How the decision model judges `.agents/lints/`. |
| `lint.fallback` | string | `"none"` | Model that judges the lints when the project's own cannot be built or fails a call. Allowed: `none`, `local`. |
| `lint.min_probability` | float | `0.8` | Lowest decision model probability a lint verdict needs. |
| `pickup` | table |  | Which issues the daemon may pick up. `egregore daemon run` refuses a project without it. |
| `pickup.assignee` | list of strings | `["@daemon","@maintainer","@none"]` | Assignees an issue may have: `@daemon` (the credentials' user), `@maintainer`, `@none`, or a login. |
| `pickup.creator` | string |  | Login of the issue's author. |
| `pickup.exclude_labels` | list of strings |  | Labels that keep an issue out. |
| `pickup.labels` | list of strings |  | Labels an issue must all carry. |
| `pickup.priority` | list of strings |  | Priorities an issue may have, such as `p0`. |
| `pickup.project` | string |  | A Linear project name, or a GitHub Projects board as `OWNER/NUMBER`. |
| `pickup.raw` | string |  | GitHub search qualifiers, GitLab query parameters, or a Linear IssueFilter as JSON. |
| `pickup.status` | list of strings |  | Tracker statuses an issue may be in. |
| `pickup.unfiltered` | boolean |  | Admits every issue the tracker lists, apart from `assignee`. |
| `review` | table |  | Review triage, merging, and the review passes agents run. |
| `review.auto_merge` | string | `"off"` | How the daemon merges passing pull requests. Allowed: `off`, `merge`, `squash`, `rebase`. |
| `review.max_diff_lines` | integer | `500` | Code lines a change may add or remove before review triage holds it. Zero turns the size hold off. |
| `review.min_probability` | float | `0.8` | Lowest classifier probability review triage accepts. |
| `review.passes` | list of strings | `["/simplify","/code-review medium"]` | Slash commands an implementing agent runs, in order, before it opens a pull request, when the machine runs a demiurge. |
| `review.size_exclude` | list of strings | `["**/tests/","crates/integration/","**/*_test.rs","**/tests.rs","**/*.md"]` | Path patterns, in `.agents/guardrails` syntax, whose lines `max_diff_lines` does not count. A list replaces the default. |
| `review.thorough_priorities` | list of strings | `["p0"]` | Priorities and labels whose issues get `/code-review xhigh` in place of the level `passes` names. |
| `review_rules_cmd` | list of strings |  | Command that review triage runs from the default branch to find diff rules that hold a pull request. It prints one JSON object per line: `{"reason": "...", "findings": ["..."]}`. |
| `snags` | table |  | Where `egregore snag` files issues met in this repository. |
| `snags.project` | string |  | Linear project, by name, that snags go to when `target` is `linear`. |
| `snags.repo` | string |  | GitHub repository, as `owner/repo`, that snags go to when `target` is `github`. |
| `snags.target` | string | `"tracker"` | Where snags go. Allowed: `tracker`, `ledger`, `github`, `linear`. |
| `snags.team_key` | string |  | Linear team that snags go to when `target` is `linear`. |
| `spec` | table |  | The spec stage that runs before an implementing agent starts. |
| `spec.destination` | string | `"issue"` | Where the spec goes: `issue`, `file`, or `both`. |
| `spec.dir` | string |  | Directory in the main checkout that holds spec files when `destination` is `file` or `both`. |
| `spec.enabled` | boolean | `false` | Runs a spec agent for each issue before an implementing agent starts. |
| `spec.review_minutes` | integer | `15` | Minutes the spec hand-over waits for the demiurge's review before it proceeds without one. |
| `tracker` | table |  | Where the repository's issues live, and the Linear states. |
| `tracker.claimed_state` | string |  | Linear state of an issue an agent works on. For Linear, defaults to `In Progress`. |
| `tracker.closed_state` | string |  | Linear state of a completed or closed issue. For Linear, defaults to `Done`. |
| `tracker.host` | string |  | Forgejo host URL. Defaults to the `[forge]` host when unset. |
| `tracker.kind` | string | `"github"` | The tracker. Allowed: `github`, `gitlab`, `linear`, `forgejo`. |
| `tracker.maintainer` | string |  | The maintainer's login, Linear email, or Linear name. Only the maintainer's moves to ready stand. Linear requires it, and elsewhere it defaults to the repository owner. |
| `tracker.not_ready_state` | string |  | Linear state of an issue that failed triage. For Linear, defaults to `Todo`. |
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
| `verify_cmd` | list of strings | `[]` | Command an agent runs to verify its change before it stops. |
| `worktree` | table |  | How agent worktrees share build output, and what the daemon runs before it removes one. |
| `worktree.shared_target_dir` | boolean | `true` | Shares one Cargo target directory between agent worktrees. |
| `worktree.teardown_cmd` | list of strings |  | Command the daemon runs in an agent worktree before it removes the worktree, such as one that stops the worktree's Docker Compose stack. A failure is logged and the worktree is still removed. |

<!-- End of the generated reference. -->

## See also

- [[Machine config]]

- [[Agent environments]]
- [[Pickup filter]]
- [[Jev]]
- [[Project boundary]]
- [[Local decision models]]
- [[Decision-model lints]]
- [[Spec stage]]
- [[Self-repair loops]]
