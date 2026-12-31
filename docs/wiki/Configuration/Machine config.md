---
summary: Every key of ~/.config/egregore/config.toml, generated from the types that parse it.
tags: [egregore/configuration]
---
# Machine config

`~/.config/egregore/config.toml` configures one machine: the repositories it manages, its harnesses and slot pools, the local models it serves, and what each agent role receives from paths on this machine. Settings that belong to a repository live in its [[Project manifest]], and `[defaults]` gives every project a value for a setting its manifest leaves out.

The [[Desktop window#The Config page|Config page of the window]] edits this file.

The first line of the file names its JSON Schema, which editors with Taplo or Tombi read for completion and validation:

```toml
#:schema https://raw.githubusercontent.com/xarillian/egregore/main/schemas/machine.schema.json
```

`egregore config migrate --write` adds the line when it is missing. `egregore config explain <key>` prints one key's row below, and `egregore config schema machine` prints the schema.

A key written `<name>` is one the file chooses, such as a repository under `[projects]`. A key written `[]` is a field of each entry in a list of tables.

## Defaults for every project

`[defaults.<table>]` takes the keys of the manifest's `[<table>]`. A setting then comes from the project's manifest, then from `[defaults]`, then from Egregore.

```toml
[defaults.spec]
enabled = true

[defaults.review]
max_diff_lines = 800

[defaults.review.passes]
claude = ["/simplify"]
```

| Manifest table or key | In `[defaults]` |
|---|---|
| `[forge]`, `[classifier]`, `[review]`, `[lint]`, `[worktree]`, `[triage]`, `[snags]`, `[spec]`, `[ci]`, `[graph]` | Accepted |
| `[queue]`, `[tracker]`, `[labels]` | Refused, since each belongs to one project |
| `default_branch`, `verify_cmd`, `guard_cmd`, `review_rules_cmd` | Refused, since each belongs to one project |
| `[snags]` `repair_priority` and `improvement_priority` | Refused, since priorities belong to one project |
| `[agents]` | Refused. `[agents.<role>]` of the machine config already adds to every project's. See [[Agent environments]]. |

- Each value is checked as the manifest checks it. A refused value makes the whole machine config fail to load.
- A project inherits key by key, inside a nested table too. A manifest that sets `review.passes.pi` still inherits `review.passes.claude`. A list in the manifest replaces the default list.
- `forge.kind`, `classifier.backend`, `snags.target`, and a `lint.backend` that the defaults name decide what the other keys of their tables mean. A manifest that names another value than the default has (or than Egregore's, when the defaults name none) inherits nothing of that table.
- `[defaults.review] thorough_priorities` reaches every project that leaves the key out. An entry such as `p0` matches nothing in a project whose [[Labels#Priorities|priorities]] have other names, or on Linear. Leave the default out to give each project its own highest priority.
- The manifest must load without the defaults, so a default never completes an invalid table.

A looping daemon applies an edit to `[defaults]` before its next pass. A sandboxed agent cannot read the machine config, so the daemon writes the `[defaults]` tables alone to `$XDG_STATE_HOME/egregore/environments/manifest_defaults.toml` and names the file in `EGREGORE_MANIFEST_DEFAULTS` (see [[Servitor sandbox]]).

Review triage applies the defaults only when the daemon runs it. In CI and by hand, it reads the manifest alone. A project whose review triage runs in CI must therefore name `[forge]` in its own manifest when its forge is not GitHub, and `backend = "local"` when its code must not reach Jev. See [[triage review#Machine defaults]].

`[defaults.review] runs` chooses where this machine runs review triage for projects that do not choose. A project that has the review workflow stays on `"ci"` whatever the default says, until its manifest names `runs`. See [[triage review#Where it runs]].

## Archons in files of their own

An archon can have a file of its own, `~/.config/egregore/archons/<name>.toml`, with the keys of `[archons.<name>]` at the top level. A project can define archons in `.agents/archons/`. `[projects."<owner>/<repo>".archons.<name>]` approves what such a file may ask for beyond the project. See [[Archons#Where an archon is defined]] and [[Archons#What a project's archon may reach]]. [[Desktop window#The Archons page]] edits these files and writes the approvals.

## Keeping the computer awake

`keep_awake` applies while an agent works (see [[Daemon pass]]). On Linux, egregore takes a `systemd-inhibit` block lock. Before systemd 257, logind did not enforce such a lock against requests from the user who holds it, so under `"computer"` an idle daemon such as hypridle can still suspend the computer. `"screen"` also blocks the idle state that these daemons watch.

## Keys

<!-- Generated from the schema by `cargo xtask schemas`. -->

| Key | Type | Default | Description |
|---|---|---|---|
| `aeon` | table |  | Turns the aeon on and sets its effort and watch interval. |
| `aeon.effort` | string | `""` | Reasoning effort the aeon runs at. An `aeon` role pool entry takes no effort of its own. |
| `aeon.instructions` | string | `""` | Text that egregore adds to the end of the prompt that starts the aeon. A running aeon reads a change at its next start. |
| `aeon.watch_minutes` | integer | `15` | Minutes between the daemon's watch prompts to the aeon. |
| `agents` | table of tables |  | Paths and servers on this machine that each role receives in every project, under the manifest's tables. |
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
| `archons` | table of tables |  | User-defined archons (long-lived persistent agents tending a domain) managed by the swarm daemon, keyed by archon name. `aeon` is the built-in resident archon. |
| `archons.<name>.agent_wakes_per_day` | integer | `20` | Maximum wakes by other agents (servitors, the aeon, or other archons) in one day in the system time zone (`0` means no limit). At the limit, their messages wait until the next local midnight. The operator, events, the schedule, alarms, retries, and reoffers still wake the archon. |
| `archons.<name>.context_limit` | integer |  | Context tokens at which the harness compacts the archon's session. A `[[role_slots]]` entry overrides it. Without it, the harness's `context_limit`, then 400,000. |
| `archons.<name>.cpu_share` | float |  | Part of all cores of the whole machine that this archon and everything it starts may use. Without it, only the shared `cpu_share` limits the archon, and a value above the shared one has no effect. |
| `archons.<name>.effort` | string | `""` | Reasoning effort passed to the harness when no `[[role_slots]]` entry overrides it. |
| `archons.<name>.harness` | string |  | Harness the archon runs on. It needs a `[harnesses.<name>]` table. The archon's `[[role_slots]]` entries override it. Without either, the archon runs on every harness in turn. |
| `archons.<name>.implement_in` | list of strings | `[]` | Projects (`owner/repo`, each with a `[projects]` table) that the archon may change: it creates worktrees there with `egregore worktree create`, commits, and opens pull requests. |
| `archons.<name>.lifecycle` | string |  | Execution lifecycle: `on_demand` (a Herdr terminal that opens at the first wake). `resident` is reserved for `[aeon]`. Allowed: `resident`, `on_demand`. |
| `archons.<name>.memory_share` | float |  | Part of the physical memory of the whole machine that this archon and everything it starts may use. Without it, only the shared `memory_share` limits the archon, and a value above the shared one has no effect. |
| `archons.<name>.model` | string |  | Model the archon runs on its `harness`, which it needs. The archon's `[[role_slots]]` entries override it. Without it, the harness's `default_model`. |
| `archons.<name>.network` | string |  | Network namespace policy for sandboxed runs. Defaults to `host` so harnesses can reach model APIs. Allowed: `none`, `host`. |
| `archons.<name>.open_pull_requests` | integer | `3` | Pull requests the archon may have open at once, over all its projects. At the limit, `egregore pr open` refuses. |
| `archons.<name>.prompt_file` | string |  | Optional path to a markdown file supplying the archon's standing system prompt. In an archon's own file, a relative path starts at the folder of that file. |
| `archons.<name>.read_only_paths` | list of strings | `[]` | Additional host files or directories (such as local repository checkouts) mounted read-only inside the sandbox. In a project's archon file, a relative path starts at the checkout, and without any entry the archon reads the checkout. |
| `archons.<name>.schedule` | table |  | Optional typed wake schedule (`every_minutes`, `daily_hours`, or both). |
| `archons.<name>.schedule.daily_hours` | list of integers | `[]` | Local wall-clock hours (0 to 23) when a scheduled wake fires each day. |
| `archons.<name>.schedule.every_minutes` | integer |  | Fixed interval in minutes between scheduled practice wakes. |
| `archons.<name>.swarm_grants` | list of strings |  | Swarm RPC capabilities granted on this archon's attenuated `EGREGORE_SWARM_SOCKET`. |
| `archons.<name>.wake` | table |  | Coalescing, pairwise pacing, retry, and silent-run reoffer rules. |
| `archons.<name>.wake.max_reoffers_per_day` | integer | `12` | Maximum silent-batch reoffers allowed per UTC day. |
| `archons.<name>.wake.max_retry_attempts` | integer | `3` | Maximum retry attempts for a failed or rate-limited wake batch. |
| `archons.<name>.wake.max_wait_secs` | integer | `2700` | Maximum seconds a pending non-operator item waits before forcing a wake. |
| `archons.<name>.wake.pairwise_base_secs` | integer | `1200` | Base backoff in seconds after replying to the same peer on the same thread. |
| `archons.<name>.wake.pairwise_reset_secs` | integer | `21600` | Quiet period in seconds after which pairwise reply backoff resets. |
| `archons.<name>.wake.reoffer_after_secs` | integer | `2700` | Seconds after a silent untouched batch before reoffering it once. |
| `archons.<name>.wake.reoffer_window_secs` | integer | `7200` | Maximum age in seconds after which a silent batch is no longer eligible for reoffer. |
| `archons.<name>.wake.settle_secs` | integer | `600` | Seconds to coalesce incoming non-operator bursts before waking the agent. |
| `archons.<name>.watch` | table |  | Optional event-source subscriptions (for example `[archons.<name>.watch.factory]`). |
| `archons.<name>.watch.factory` | table |  | Optional subscription to factory state transitions (`pr_merged`, `pr_closed`, `pr_opened`, `run_ended`). |
| `archons.<name>.watch.factory.events` | list of strings |  | Factory state changes to deliver. Defaults to `["pr_merged", "pr_closed"]`. |
| `archons.<name>.watch.factory.priority` | string |  | Mailbox priority for delivered factory notifications. Defaults to `waking`. Allowed: `waking`, `passive`. |
| `archons.<name>.watch.factory.repos` | list of strings | `[]` | Repositories (`owner/repo`) to watch; an empty list watches every repository managed by the daemon. |
| `cpu_share` | float | `0.75` | CPU rate limit: the part of all cores that every agent and everything it starts may use together. It applies on Linux, where agents run in the systemd slice `egregore-agents.slice`. |
| `decision` | table |  | Local decision models for triage. |
| `decision.default` | string |  | Names the model triage uses when neither the command line nor the project chooses one. |
| `decision.models` | table of tables |  | Local decision models by name, each a model file and the command that serves it. |
| `decision.models.<name>.command` | list of strings | `["chorus-decide"]` | Command that runs the model, with the model path appended as its last argument. |
| `decision.models.<name>.path` | string |  | Absolute path to the model file, passed to `command` as its last argument. |
| `default_cooldown_minutes` | integer | `30` | Minutes the daemon avoids a harness after a rate limit that names no reset time. |
| `defaults` | table |  | Values each project's manifest inherits for the keys it leaves out, one table per manifest table. Review triage in CI never reads them. |
| `defaults.adversarial_review` | table |  | The review of each change by another agent before its pull request opens. |
| `defaults.adversarial_review.antigravity` | table |  | Who reviews the changes from Antigravity. |
| `defaults.adversarial_review.antigravity.by` | string | `"claude"` | The harness that reviews, or `random` to pick one of `adversarial_review.random` for each review. Allowed: `claude`, `antigravity`, `pi`, `random`. |
| `defaults.adversarial_review.antigravity.model` | string |  | The model that reviews. Without it, the reviewing harness's `default_model`. Not allowed with `by = "random"`. |
| `defaults.adversarial_review.claude` | table |  | Who reviews the changes from Claude Code. |
| `defaults.adversarial_review.claude.by` | string | `"antigravity"` | The harness that reviews, or `random` to pick one of `adversarial_review.random` for each review. Allowed: `claude`, `antigravity`, `pi`, `random`. |
| `defaults.adversarial_review.claude.model` | string |  | The model that reviews. Without it, the reviewing harness's `default_model`. Not allowed with `by = "random"`. |
| `defaults.adversarial_review.enabled` | boolean | `false` | Has another agent review each change before its pull request opens. The implementing agent decides which findings it acts on. |
| `defaults.adversarial_review.pi` | table |  | Who reviews the changes from pi. |
| `defaults.adversarial_review.pi.by` | string | `"claude"` | The harness that reviews, or `random` to pick one of `adversarial_review.random` for each review. Allowed: `claude`, `antigravity`, `pi`, `random`. |
| `defaults.adversarial_review.pi.model` | string |  | The model that reviews. Without it, the reviewing harness's `default_model`. Not allowed with `by = "random"`. |
| `defaults.adversarial_review.random` | list of strings | `[]` | What `by = "random"` picks from for each review, each written `<harness>:<model>`. `<harness>:` stands for the harness's `default_model`. An empty list stands for the `default_model` of each harness with slots. |
| `defaults.adversarial_review.reviews` | integer | `1` | The most reviews of one change, at least 1. The reviews end earlier when one finds nothing. |
| `defaults.adversarial_review.steps` | list of strings | `["Assume that the change is wrong, and try to prove it.","Look for bugs, acceptance criteria that it does not meet, missing tests, and security problems.","Report each problem with its file, its line, and an example that fails."]` | Instructions for the reviewer, in order, whatever its harness. A list replaces the default. |
| `defaults.ci` | table |  | When and how often the daemon hands a pull request to an agent for repair. |
| `defaults.ci.max_repair_attempts` | integer | `2` | CI repairs a pull request's head gets, and separately conflict hand-overs, before the maintainer takes over. Also limits how often review triage sends one pull request back, over all its heads. |
| `defaults.ci.repair_delay_minutes` | integer | `10` | Minutes a workflow must keep failing on a pull request, counted from its first failure in a row, before the daemon hands it to an agent to repair. |
| `defaults.classifier` | table |  | The classifier that triages issues and pull requests. |
| `defaults.classifier.backend` | string |  | Which classifier runs. Naming one beats the machine's `[decision] default`. Allowed: `jev`, `harness`, `none`, `local`. |
| `defaults.classifier.command` | list of strings |  | Harness command the `harness` backend runs. |
| `defaults.classifier.model` | string |  | Model the backend runs, such as a Jev version. |
| `defaults.classifier.samples` | integer | `3` | Votes the `harness` backend takes per question. |
| `defaults.forge` | table |  | Where the repository and its pull requests live. |
| `defaults.forge.host` | string |  | GitLab or Forgejo host URL. For GitLab, defaults to `https://gitlab.com`. Forgejo requires one here or in `[tracker]`. |
| `defaults.forge.kind` | string | `"github"` | The forge. Allowed: `github`, `gitlab`, `forgejo`. |
| `defaults.graph` | table |  | What the dependency graph from `egregore graph` shows. |
| `defaults.graph.finished` | boolean | `false` | Lists every finished issue of the tracker project, not only those that block an open issue. Suits a project with an end, such as a Linear project, where finished issues show how far it has come. |
| `defaults.lint` | table |  | How the decision model judges `.agents/lints/`. |
| `defaults.lint.backend` | string |  | Which classifier judges the lints. Without it, `[classifier]` judges them. Allowed: `jev`, `harness`, `none`, `local`. |
| `defaults.lint.command` | list of strings |  | Harness command the lints' `harness` backend runs. |
| `defaults.lint.exclude` | list of strings | `[]` | Path patterns, in `.agents/guardrails` syntax, that no lint judges. |
| `defaults.lint.fallback` | string | `"none"` | Model that judges the lints when their judge cannot be built or fails a call. Allowed: `none`, `local`. |
| `defaults.lint.model` | string |  | Model the lints' backend runs. |
| `defaults.lint.run` | string | `"both"` | Where lints run: `before` a pull request opens, in `ci`, or `both`. Allowed: `both`, `before`, `ci`. |
| `defaults.lint.samples` | integer |  | Votes the lints' `harness` backend takes per question. |
| `defaults.lint.thresholds` | list of tables | `[{"at_least":0.8,"result":"pass"},{"at_least":0.0,"result":"fail"}]` | What a lint does at each confidence, from the highest `at_least` down to 0. A lint file's `thresholds` replaces them. |
| `defaults.lint.thresholds[].at_least` | float |  | Lowest summed probability of a rule's passing choices that gets `result`, from 0 to 1. |
| `defaults.lint.thresholds[].result` | string |  | What a lint does with a change. Later variants are worse. Allowed: `pass`, `warn`, `hold`, `fail`. |
| `defaults.review` | table |  | Review triage, merging, and the self-review of implementing agents. |
| `defaults.review.auto_merge` | string | `"off"` | How the daemon merges passing pull requests. Allowed: `off`, `merge`, `squash`, `rebase`. |
| `defaults.review.max_diff_lines` | integer | `500` | Code lines a change may add or remove before review triage holds it. Zero turns the size hold off. |
| `defaults.review.passes` | table |  | Self-review steps of each harness, in order. A step is a slash command or an instruction in words, and an empty list turns self-review off for that harness. |
| `defaults.review.passes.antigravity` | list of strings | `["Remove duplicated and unneeded code from the change.","Review the change for bugs."]` | Self-review steps of an agent on Antigravity. |
| `defaults.review.passes.claude` | list of strings | `["/simplify","/code-review medium"]` | Self-review steps of an agent on Claude Code. |
| `defaults.review.passes.pi` | list of strings | `["Remove duplicated and unneeded code from the change.","Review the change for bugs."]` | Self-review steps of an agent on pi. |
| `defaults.review.runs` | string | `"daemon"` | Where review triage runs: in the `daemon` on this machine, or in a `ci` workflow of the repository. A project that has the review workflow and does not set this key uses `ci`, whatever the machine's default is. Allowed: `daemon`, `ci`. |
| `defaults.review.self` | boolean | `true` | Whether an implementing agent reviews its own change before it opens a pull request. |
| `defaults.review.size_exclude` | list of strings | `["**/tests/","crates/integration/","**/*_test.rs","**/tests.rs","**/*.md"]` | Path patterns, in `.agents/guardrails` syntax, whose lines `max_diff_lines` does not count. A list replaces the default. |
| `defaults.review.thorough_priorities` | list of strings |  | Priorities and labels whose issues get `/code-review xhigh` in Claude Code, in place of the level that `passes.claude` names. Defaults to the project's highest priority. |
| `defaults.review.thresholds` | list of tables | `[{"at_least":0.8,"result":"pass"},{"at_least":0.0,"result":"hold"}]` | What a review rule does with a change at each confidence, from the highest `at_least` down to 0. A rule file's `thresholds` replaces them, and the strictest result of all rules applies. |
| `defaults.review.thresholds[].at_least` | float |  | Lowest summed probability of a rule's passing choices that gets `result`, from 0 to 1. |
| `defaults.review.thresholds[].result` | string |  | What review triage does with a change. Later variants are stricter. Allowed: `pass`, `fix`, `hold`. |
| `defaults.snags` | table |  | Where `egregore snag` files snags about this project, and at which priorities. |
| `defaults.snags.file_issues` | boolean | `false` | Files each snag that an agent reports as an issue. While it is off, egregore records snags on this computer only. |
| `defaults.snags.project` | string |  | Linear project, by name, that snags go to when `target` is `linear`. |
| `defaults.snags.repo` | string |  | GitHub repository, as `owner/repo`, that snags go to when `target` is `github`. |
| `defaults.snags.target` | string | `"tracker"` | Where snags go while `file_issues` is on. Allowed: `tracker`, `ledger`, `github`, `linear`. |
| `defaults.snags.team_key` | string |  | Linear team that snags go to when `target` is `linear`. |
| `defaults.spec` | table |  | The spec stage that runs before an implementing agent starts. |
| `defaults.spec.approval` | string | `"aeon"` | Who approves each spec before an implementing agent starts. Without an `[aeon]` table in the machine config, the operator approves every spec. Allowed: `aeon`, `operator`, `both`. |
| `defaults.spec.dir` | string | `".agents/specs"` | Relative directory in the issue's worktree that holds the spec file. Git ignores it. |
| `defaults.spec.enabled` | boolean | `false` | Runs a spec agent for each issue before an implementing agent starts. |
| `defaults.triage` | table |  | The triage workflow and what a failed issue verdict does. |
| `defaults.triage.environment` | string | `"Triage"` | GitHub Actions environment that holds `TYPESAFE_API_KEY`. `egregore sync` writes it into the caller workflow. |
| `defaults.triage.on_fail` | string | `"move_and_comment"` | What a failing issue verdict does to the issue. Allowed: `move_and_comment`, `move`, `comment`, `none`. |
| `defaults.triage.thresholds` | list of tables | `[{"at_least":0.8,"result":"pass"},{"at_least":0.0,"result":"fail"}]` | What an issue rule does with an issue at each confidence, from the highest `at_least` down to 0. A rule file's `thresholds` replaces them, and the strictest result of all rules applies. |
| `defaults.triage.thresholds[].at_least` | float |  | Lowest summed probability of a rule's passing choices that gets `result`, from 0 to 1. |
| `defaults.triage.thresholds[].result` | string |  | What issue triage does with an issue. Later variants are stricter. Allowed: `pass`, `ask`, `fail`. |
| `defaults.worktree` | table |  | How agent worktrees share build output, and what the daemon runs before it removes one. |
| `defaults.worktree.shared_target_dir` | boolean | `true` | Shares compiled dependencies between agent worktrees. Each worktree keeps the workspace's own crates to itself. |
| `defaults.worktree.teardown_cmd` | list of strings |  | Command the daemon runs in an agent worktree before it removes the worktree, such as one that stops the worktree's Docker Compose stack. A failure is logged and the worktree is still removed. |
| `github_app` | table |  | The GitHub App that agents act as when the machine runs as the servitor. |
| `github_app.app_id` | integer |  | ID of the GitHub App that agents act as when the machine runs as the servitor. |
| `github_app.installation_id` | integer |  | ID of the App's installation on the repositories egregore manages. |
| `github_app.private_key_path` | string |  | Path to the App's private key file. A leading `~/` expands to the home directory. |
| `harnesses` | table of tables |  | Harnesses on this machine, one table per harness name. Their order is the order of a role pool that has no `[[role_slots]]` entries. |
| `harnesses.<name>.context_limit` | integer |  | Context tokens at which an agent on this harness compacts. Without it, 400,000. `claude` takes 100,000 or more and the other harnesses 50,000 or more, up to 1,000,000 and the model's context window. |
| `harnesses.<name>.daytime_slots` | integer |  | Agents of this harness that may run at once during the daytime window. |
| `harnesses.<name>.default_effort` | string | `""` | Reasoning effort a role pool entry on this harness runs at when it names none. |
| `harnesses.<name>.default_model` | string | `""` | Model a role pool entry on this harness runs when it names none. |
| `harnesses.<name>.nighttime_slots` | integer |  | Agents of this harness that may run at once outside the daytime window. |
| `harnesses.<name>.stall_minutes` | integer | `30` | Minutes an agent of this harness may go without the step its stage expects before the stall watch nudges it. |
| `identity` | string |  | Who agents and the daemon act as on forges and trackers. Without it, a machine with `[github_app]` acts as `servitor` and any other machine as `operator`. Allowed: `operator`, `servitor`. |
| `interface` | table |  | Terminal interface presentation settings (`show` and `interface_mode`). |
| `interface.interface_mode` | string | `"auto"` | Whether the daemon's interface draws in day mode, night mode, or the mode closer to the terminal's background. Allowed: `day`, `night`, `auto`. |
| `interface.show` | string | `"daemon"` | Which pane has the focus in the tab of the interface once bare `egregore` has started: the daemon's interface or the aeon. egregore's own window shows its Home page in front of that tab. Allowed: `daemon`, `aeon`. |
| `keep_awake` | string | `"computer"` | What egregore keeps awake while an agent works: nothing, the computer, or the computer and its screen. Allowed: `off`, `computer`, `screen`. |
| `max_session_stalls` | integer | `2` | Times one agent session may stall. The daemon resumes the session after each stall before the last, and asks the operator after the last. At `1`, it asks after the first. |
| `memory_share` | float | `0.5` | Memory rate limit: the part of the physical memory that every agent and everything it starts may use together. At the limit, the kernel stops a process, and no agent starts until memory is free. It applies on Linux. |
| `notify` | table |  | Where the maintainer hears about pending decisions. |
| `notify.herdr` | table |  | Points Herdr at the aeon terminal when a thread waits on the operator. |
| `notify.herdr.action` | string |  | What Herdr does with the aeon terminal: `focus` switches to it and `peek` shows it without switching. Allowed: `focus`, `peek`. |
| `poll_interval_secs` | integer | `300` | Seconds between daemon passes. |
| `projects` | table of tables |  | Repositories that `egregore run` manages, one table per `owner/repo`. |
| `projects.<name>.agents` | table of tables |  | What each agent role gets from this machine in this repository alone, on top of `[agents.<role>]`. Every path is on the machine. |
| `projects.<name>.agents.<name>.antigravity` | table |  | Settings and hooks only Antigravity reads. |
| `projects.<name>.agents.<name>.antigravity.hooks` | string |  | Hooks file merged into the user's Antigravity hooks. |
| `projects.<name>.agents.<name>.antigravity.settings` | table | `{}` | Antigravity `config.json` settings, such as `plugins`, merged over the user's. |
| `projects.<name>.agents.<name>.claude` | table |  | Settings only Claude Code reads. |
| `projects.<name>.agents.<name>.claude.settings` | table | `{}` | Claude Code settings, such as `enabledPlugins`, merged over the baseline settings. |
| `projects.<name>.agents.<name>.commands` | list of strings | `[]` | Slash command or prompt template files. |
| `projects.<name>.agents.<name>.context_files` | list of strings | `[]` | Instruction files added to the agent's context. |
| `projects.<name>.agents.<name>.exclude_skills` | list of strings | `[]` | Skills, or directories of them, taken back out of what `skills` gives. |
| `projects.<name>.agents.<name>.mcp_servers` | table of tables |  | MCP servers the role receives, defined here by name, each a `command` or a `url`, over `user_mcp_servers`. |
| `projects.<name>.agents.<name>.mcp_servers.<name>.command` | list of strings |  | Command that starts a stdio server. |
| `projects.<name>.agents.<name>.mcp_servers.<name>.env` | table of strings |  | Environment variables for the `command`. |
| `projects.<name>.agents.<name>.mcp_servers.<name>.headers` | table of strings |  | HTTP headers sent to the `url`. |
| `projects.<name>.agents.<name>.mcp_servers.<name>.url` | string |  | URL of an HTTP server. |
| `projects.<name>.agents.<name>.model_attribution` | boolean |  | Allows the agent's commits and pull request descriptions to carry model attribution, such as a `Co-Authored-By` trailer naming a model. Off by default. |
| `projects.<name>.agents.<name>.no_context` | boolean | `false` | Silences the warning the daemon logs when a role gets the baseline alone. |
| `projects.<name>.agents.<name>.pi` | table |  | Extensions only pi loads. |
| `projects.<name>.agents.<name>.pi.extensions` | list of strings | `[]` | pi extensions loaded on top of the user's own packages. |
| `projects.<name>.agents.<name>.skills` | list of strings | `[]` | Skill directories, each holding a `SKILL.md`, or directories whose subdirectories are skills. |
| `projects.<name>.agents.<name>.user_mcp_servers` | list of strings | `[]` | Names of MCP servers from the harness's own setup that the role receives, signed in as the user is. |
| `projects.<name>.archons` | table of tables |  | What the repository's archon files may ask for beyond the project, keyed by the name of the file without `.toml`. |
| `projects.<name>.archons.<name>.read_only_paths` | list of strings | `[]` | Host paths outside the checkout, absolute or starting with `~/`, that the archon's file may name in its `read_only_paths`. Each covers everything under it. |
| `projects.<name>.archons.<name>.swarm_grants` | list of strings |  | Swarm RPC capabilities that the archon's file may list in its `swarm_grants`. |
| `projects.<name>.max_concurrent` | integer |  | Most agents the daemon runs on the repository at once. Without it, only the harness slots limit them. |
| `projects.<name>.path` | string |  | Path to the repository's main checkout on this machine. |
| `role_slots` | list of tables |  | Ordered pools of harness, model, and effort for each role. A role without entries draws from the harnesses. |
| `role_slots[].context_limit` | integer |  | Context tokens the role is limited to on this entry. Without it, the archon's `context_limit`, then the harness's, then 400,000. |
| `role_slots[].daytime_slots` | integer |  | Agents of the role this entry may run at once during the daytime window. |
| `role_slots[].effort` | string |  | Reasoning effort the role runs at. Without it, the harness's `default_effort`. |
| `role_slots[].harness` | string |  | Harness the role runs on. It needs a `[harnesses.<name>]` table. |
| `role_slots[].mode` | string |  | Harness-specific agent mode. Only archon (`aeon` or `[archons.<name>]`) entries take one. |
| `role_slots[].model` | string |  | Model the role runs. Without it, the harness's `default_model`. |
| `role_slots[].nighttime_slots` | integer |  | Agents of the role this entry may run at once outside the daytime window. |
| `role_slots[].role` | string |  | Role the entry serves. |
| `sandbox` | table |  | What the sandbox every servitor runs in keeps read-only in every repository. |
| `sandbox.read_only` | list of strings | `[".git/config",".git/hooks/",".git/worktrees/*/commondir",".git/worktrees/*/gitdir",".git/worktrees/*/config.worktree",".agents/worktrees/*/.git"]` | Paths relative to each repository's main checkout that no servitor can write, whatever the project's `.agents/guardrails` says and whatever the operator approved. A trailing `/` names a directory, and a `*` matches any run of characters within one path component. The defaults keep git from running a program a servitor named: the shared git config and hooks, and each worktree's pointers to its git directory. |
| `schedule` | table |  | The daytime window, in which harnesses use their daytime slots. |
| `schedule.daytime_end_hour` | integer | `22` | Local hour (0 to 23) when the daytime window closes. An end before the start wraps past midnight. |
| `schedule.daytime_start_hour` | integer | `8` | Local hour (0 to 23) when the daytime window opens and harnesses switch to their daytime slots. |
| `strata` | table of tables |  | Local Strata servers that egregore starts before a pi agent runs on their model. |
| `strata.<name>.base_url` | string | `"http://127.0.0.1:8080"` | URL where the server answers OpenAI-compatible requests. |
| `strata.<name>.idle_stop_minutes` | integer | `30` | Minutes a server that egregore started may go unused before the running daemon stops it. Zero keeps it running until the daemon stops. |
| `strata.<name>.min_free_ram_gib` | integer | `12` | GiB of free memory the machine must have before egregore runs `serve`. |
| `strata.<name>.ready_timeout_secs` | integer | `300` | Seconds egregore waits for the server to answer after `serve` exits. |
| `strata.<name>.serve` | list of strings |  | Command that starts the server when no server answers. It must exit once the server is ready. |
| `strata.<name>.stop` | list of strings |  | Command that stops a server that egregore started. Without it, egregore leaves every server running. |
| `undo_secs` | integer | `8` | Seconds in which the operator can undo a change from the window. The daemon holds a reply, an answer, Play, a start or a resume of an issue, and a wake of an archon or a message to it until the time ends. Every other change applies at once, such as Pause, Stop, and a new key. |

<!-- End of the generated reference. -->

## See also

- [[Project manifest]]
- [[Agent environments]]
- [[Harness slots]]
- [[Local coding model]]
- [[Local decision models]]
