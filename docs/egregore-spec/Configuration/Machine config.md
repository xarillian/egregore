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

## Keys

<!-- Generated from the schema by `EGREGORE_BLESS=1 cargo test -p egregore-domain schema`. -->

| Key | Type | Default | Description |
|---|---|---|---|
| `aeon` | table |  | Turns the aeon on and sets its effort and watch interval. |
| `aeon.effort` | string | `""` | Reasoning effort the aeon runs at. An `aeon` role pool entry takes no effort of its own. |
| `aeon.interface_mode` | string | `"auto"` | Whether the daemon's interface draws in day mode, night mode, or the mode closer to the terminal's background. Allowed: `day`, `night`, `auto`. |
| `aeon.show` | string | `"daemon"` | Which pane Herdr shows once bare `egregore` has started: the daemon's interface or the aeon. Allowed: `daemon`, `aeon`. |
| `aeon.watch_minutes` | integer | `15` | Minutes between the daemon's watch prompts to the aeon. |
| `agents` | table |  | Paths and servers on this machine that each role receives in every project, under the manifest's tables. |
| `agents.aeon` | table |  | What one role receives on top of the baseline. |
| `agents.aeon.antigravity` | table |  | Settings and hooks only Antigravity reads. |
| `agents.aeon.antigravity.hooks` | string |  | Hooks file merged into the user's Antigravity hooks. |
| `agents.aeon.antigravity.settings` | table | `{}` | Antigravity `config.json` settings, such as `plugins`, merged over the user's. |
| `agents.aeon.claude` | table |  | Settings only Claude Code reads. |
| `agents.aeon.claude.settings` | table | `{}` | Claude Code settings, such as `enabledPlugins`, merged over the baseline settings. |
| `agents.aeon.commands` | list of strings | `[]` | Slash command or prompt template files. |
| `agents.aeon.context_files` | list of strings | `[]` | Instruction files added to the agent's context. |
| `agents.aeon.exclude_skills` | list of strings | `[]` | Skills, or directories of them, taken back out of what `skills` gives. |
| `agents.aeon.mcp_servers` | table of tables |  | MCP servers the role receives, defined here by name, each a `command` or a `url`, over `user_mcp_servers`. |
| `agents.aeon.mcp_servers.<name>.command` | list of strings |  | Command that starts a stdio server. |
| `agents.aeon.mcp_servers.<name>.env` | table of strings |  | Environment variables for the `command`. |
| `agents.aeon.mcp_servers.<name>.headers` | table of strings |  | HTTP headers sent to the `url`. |
| `agents.aeon.mcp_servers.<name>.url` | string |  | URL of an HTTP server. |
| `agents.aeon.no_context` | boolean | `false` | Silences the warning the daemon logs when a role gets the baseline alone. |
| `agents.aeon.pi` | table |  | Extensions only pi loads. |
| `agents.aeon.pi.extensions` | list of strings | `[]` | pi extensions loaded on top of the user's own packages. |
| `agents.aeon.skills` | list of strings | `[]` | Skill directories, each holding a `SKILL.md`, or directories whose subdirectories are skills. |
| `agents.aeon.user_mcp_servers` | list of strings | `[]` | Names of MCP servers from the harness's own setup that the role receives, signed in as the user is. |
| `agents.implementation` | table |  | What one role receives on top of the baseline. |
| `agents.implementation.antigravity` | table |  | Settings and hooks only Antigravity reads. |
| `agents.implementation.antigravity.hooks` | string |  | Hooks file merged into the user's Antigravity hooks. |
| `agents.implementation.antigravity.settings` | table | `{}` | Antigravity `config.json` settings, such as `plugins`, merged over the user's. |
| `agents.implementation.claude` | table |  | Settings only Claude Code reads. |
| `agents.implementation.claude.settings` | table | `{}` | Claude Code settings, such as `enabledPlugins`, merged over the baseline settings. |
| `agents.implementation.commands` | list of strings | `[]` | Slash command or prompt template files. |
| `agents.implementation.context_files` | list of strings | `[]` | Instruction files added to the agent's context. |
| `agents.implementation.exclude_skills` | list of strings | `[]` | Skills, or directories of them, taken back out of what `skills` gives. |
| `agents.implementation.mcp_servers` | table of tables |  | MCP servers the role receives, defined here by name, each a `command` or a `url`, over `user_mcp_servers`. |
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
| `agents.spec.mcp_servers` | table of tables |  | MCP servers the role receives, defined here by name, each a `command` or a `url`, over `user_mcp_servers`. |
| `agents.spec.mcp_servers.<name>.command` | list of strings |  | Command that starts a stdio server. |
| `agents.spec.mcp_servers.<name>.env` | table of strings |  | Environment variables for the `command`. |
| `agents.spec.mcp_servers.<name>.headers` | table of strings |  | HTTP headers sent to the `url`. |
| `agents.spec.mcp_servers.<name>.url` | string |  | URL of an HTTP server. |
| `agents.spec.no_context` | boolean | `false` | Silences the warning the daemon logs when a role gets the baseline alone. |
| `agents.spec.pi` | table |  | Extensions only pi loads. |
| `agents.spec.pi.extensions` | list of strings | `[]` | pi extensions loaded on top of the user's own packages. |
| `agents.spec.skills` | list of strings | `[]` | Skill directories, each holding a `SKILL.md`, or directories whose subdirectories are skills. |
| `agents.spec.user_mcp_servers` | list of strings | `[]` | Names of MCP servers from the harness's own setup that the role receives, signed in as the user is. |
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
| `harnesses.<name>.daytime_slots` | integer |  | Agents of this harness that may run at once during the daytime window. |
| `harnesses.<name>.default_effort` | string | `""` | Reasoning effort a role pool entry on this harness runs at when it names none. |
| `harnesses.<name>.default_model` | string | `""` | Model a role pool entry on this harness runs when it names none. |
| `harnesses.<name>.nighttime_slots` | integer |  | Agents of this harness that may run at once outside the daytime window. |
| `harnesses.<name>.stall_minutes` | integer | `30` | Minutes an agent of this harness may go without the step its stage expects before the stall watch nudges it. |
| `identity` | string |  | Who agents and the daemon act as on forges and trackers. Without it, a machine with `[github_app]` acts as `servitor` and any other machine as `operator`. Allowed: `operator`, `servitor`. |
| `notify` | table |  | Where the maintainer hears about pending decisions. |
| `notify.discord` | table |  | Sends decisions to the maintainer as Discord direct messages. |
| `notify.discord.user_id` | string |  | Numeric Discord user ID of the maintainer. |
| `notify.herdr` | table |  | Points Herdr at the aeon terminal when a decision waits. |
| `notify.herdr.action` | string |  | What Herdr does with the aeon terminal: `focus` switches to it and `peek` shows it without switching. Allowed: `focus`, `peek`. |
| `poll_interval_secs` | integer | `300` | Seconds between daemon passes. |
| `projects` | table of tables |  | Repositories that `egregore run` manages, one table per `owner/repo`. |
| `projects.<name>.max_concurrent` | integer |  | Most agents the daemon runs on the repository at once. Without it, only the harness slots limit them. |
| `projects.<name>.path` | string |  | Path to the repository's main checkout on this machine. |
| `role_slots` | list of tables |  | Ordered pools of harness, model, and effort for each role. A role without entries draws from the harnesses. |
| `role_slots[].daytime_slots` | integer |  | Agents of the role this entry may run at once during the daytime window. |
| `role_slots[].effort` | string |  | Reasoning effort the role runs at. Without it, the harness's `default_effort`. |
| `role_slots[].harness` | string |  | Harness the role runs on. It needs a `[harnesses.<name>]` table. |
| `role_slots[].mode` | string |  | Harness-specific agent mode. Only `aeon` entries take one. |
| `role_slots[].model` | string |  | Model the role runs. Without it, the harness's `default_model`. |
| `role_slots[].nighttime_slots` | integer |  | Agents of the role this entry may run at once outside the daytime window. |
| `role_slots[].role` | string |  | Role the entry serves. Allowed: `spec`, `implementation`, `aeon`. |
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
