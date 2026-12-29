---
summary: Every key of ~/.config/egregore/config.toml, generated from the types that parse it.
tags: [egregore/configuration]
---
# Machine config

`~/.config/egregore/config.toml` configures one machine: the repositories it manages, its harnesses and slot pools, the local models it serves, and what each agent role receives from paths on this machine. Settings that belong to a repository live in its [[Project manifest]].

The first line of the file names its JSON Schema, which editors with Taplo or Tombi read for completion and validation:

```toml
#:schema https://raw.githubusercontent.com/xarillian/egregore/main/schemas/machine.schema.json
```

`egregore config migrate --write` adds the line when it is missing. `egregore config explain <key>` prints one key's row below, and `egregore config schema machine` prints the schema.

A key written `<name>` is one the file chooses, such as a repository under `[projects]`. A key written `[]` is a field of each entry in a list of tables.

## Keeping the computer awake

`keep_awake` applies while an agent works (see [[Daemon pass]]). On Linux, egregore takes a `systemd-inhibit` block lock. Before systemd 257, logind did not enforce such a lock against requests from the user who holds it, so under `"computer"` an idle daemon such as hypridle can still suspend the computer. `"screen"` also blocks the idle state that these daemons watch.

## Keys

<!-- Generated from the schema by `cargo xtask schemas`. -->

| Key | Type | Default | Description |
|---|---|---|---|
| `aeon` | table |  | Turns the aeon on and sets its effort and watch interval. |
| `aeon.effort` | string | `""` | Reasoning effort the aeon runs at. An `aeon` role pool entry takes no effort of its own. |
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
| `archons.<name>.budget` | table |  | Wake, outbound write, turn duration, and optional spend caps. |
| `archons.<name>.budget.max_budget_usd` | float |  | Optional per-turn spend cap in US dollars forwarded to harnesses that support it. |
| `archons.<name>.budget.max_turn_secs` | integer | `600` | Maximum duration in seconds allowed for a single turn. |
| `archons.<name>.budget.max_wakes_per_day` | integer | `48` | Maximum wakes permitted per UTC day before holding further wakes. |
| `archons.<name>.budget.max_writes_per_hour` | integer | `16` | Maximum outbound writes permitted per hour (0 disables the write cap). |
| `archons.<name>.context_limit` | integer |  | Context tokens at which egregore asks the archon for a handoff note and starts a new session, on any harness. A `[[role_slots]]` entry overrides it. Without it, the harness's `context_limit`, then 400,000. A model with a smaller context window hands off at 80% of it. |
| `archons.<name>.cpu_share` | float |  | Part of all cores of the whole machine that this archon and everything it starts may use. Without it, only the shared `cpu_share` limits the archon, and a value above the shared one has no effect. |
| `archons.<name>.effort` | string | `""` | Reasoning effort passed to the harness when no `[[role_slots]]` entry overrides it. |
| `archons.<name>.idle_ttl_secs` | integer | `3000` | Seconds an `on_demand` worker stays warm after a turn before hibernating (0 means cold single-turn). |
| `archons.<name>.lifecycle` | string |  | Execution lifecycle: `on_demand` (warm daemon-owned stdio worker). `resident` is reserved for `[aeon]`. Allowed: `resident`, `on_demand`. |
| `archons.<name>.memory_share` | float |  | Part of the physical memory of the whole machine that this archon and everything it starts may use. Without it, only the shared `memory_share` limits the archon, and a value above the shared one has no effect. |
| `archons.<name>.network` | string |  | Network namespace policy for sandboxed runs. Defaults to `host` so harnesses can reach model APIs. Allowed: `none`, `host`. |
| `archons.<name>.prompt_file` | string |  | Optional path to a markdown file supplying the archon's standing system prompt. |
| `archons.<name>.read_only_paths` | list of strings | `[]` | Additional host files or directories (such as local repository checkouts) mounted read-only inside the sandbox. |
| `archons.<name>.sandbox` | string |  | Filesystem isolation profile for the archon process. Defaults to `read_only`. Allowed: `workspace`, `read_only`, `unsandboxed`. |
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
| `digest` | table |  | The morning digest email. |
| `digest.enabled` | boolean | `true` | Sends the morning digest email. |
| `digest.from` | string |  | Address the digest comes from. |
| `digest.hour` | integer |  | Local hour (0 to 23) the digest goes out. |
| `digest.to` | string |  | Address the digest goes to. |
| `github_app` | table |  | The GitHub App that agents act as when the machine runs as the servitor. |
| `github_app.app_id` | integer |  | ID of the GitHub App that agents act as when the machine runs as the servitor. |
| `github_app.installation_id` | integer |  | ID of the App's installation on the repositories egregore manages. |
| `github_app.private_key_path` | string |  | Path to the App's private key file. A leading `~/` expands to the home directory. |
| `harnesses` | table of tables |  | Harnesses on this machine, one table per harness name. Their order is the order of a role pool that has no `[[role_slots]]` entries. |
| `harnesses.<name>.context_limit` | integer |  | Context tokens at which an agent on this harness compacts, or an archon on it hands off to a new session. Without it, 400,000. `claude` takes 100,000 or more and the other harnesses 50,000 or more, up to 1,000,000 and the model's context window. |
| `harnesses.<name>.daytime_slots` | integer |  | Agents of this harness that may run at once during the daytime window. |
| `harnesses.<name>.default_effort` | string | `""` | Reasoning effort a role pool entry on this harness runs at when it names none. |
| `harnesses.<name>.default_model` | string | `""` | Model a role pool entry on this harness runs when it names none. |
| `harnesses.<name>.nighttime_slots` | integer |  | Agents of this harness that may run at once outside the daytime window. |
| `harnesses.<name>.stall_minutes` | integer | `30` | Minutes an agent of this harness may go without the step its stage expects before the stall watch nudges it. |
| `identity` | string |  | Who agents and the daemon act as on forges and trackers. Without it, a machine with `[github_app]` acts as `servitor` and any other machine as `operator`. Allowed: `operator`, `servitor`. |
| `interface` | table |  | Terminal interface presentation settings (`show` and `interface_mode`). |
| `interface.interface_mode` | string | `"auto"` | Whether the daemon's interface draws in day mode, night mode, or the mode closer to the terminal's background. Allowed: `day`, `night`, `auto`. |
| `interface.show` | string | `"daemon"` | Which pane Herdr shows once bare `egregore` has started: the daemon's interface or the aeon. Allowed: `daemon`, `aeon`. |
| `keep_awake` | string | `"computer"` | What egregore keeps awake while an agent works: nothing, the computer, or the computer and its screen. Allowed: `off`, `computer`, `screen`. |
| `memory_share` | float | `0.5` | Memory rate limit: the part of the physical memory that every agent and everything it starts may use together. At 90% of it, builds slow down, and at all of it, the kernel stops a process. It applies on Linux. |
| `notify` | table |  | Where the maintainer hears about pending decisions. |
| `notify.herdr` | table |  | Points Herdr at the aeon terminal when a thread waits on the operator. |
| `notify.herdr.action` | string |  | What Herdr does with the aeon terminal: `focus` switches to it and `peek` shows it without switching. Allowed: `focus`, `peek`. |
| `poll_interval_secs` | integer | `300` | Seconds between daemon passes. |
| `projects` | table of tables |  | Repositories that `egregore run` manages, one table per `owner/repo`. |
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

<!-- End of the generated reference. -->

## See also

- [[Project manifest]]
- [[Agent environments]]
- [[Harness slots]]
- [[Local coding model]]
- [[Local decision models]]
