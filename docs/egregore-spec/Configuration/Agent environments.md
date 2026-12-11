---
summary: What each agent role receives, the baseline every agent gets, and how each harness is given its environment.
tags: [egregore/configuration]
---
# Agent environments

Egregore chooses what each agent it launches sees. An agent gets the baseline, plus what its role's `[agents.<role>]` tables in the machine config and in `.agents/egregore.toml` name, and nothing else the machine has installed. Each harness starts with its own discovery turned off and is pointed at a directory Egregore writes for the launch. The table is an allowlist: anything not in it is absent, and a skill outside it is absent by name and description too.

## The tables

Both files take one optional table per role. The roles are the ones the daemon launches: `spec`, `implementation` (which also covers CI repair, conflict hand-over, and comment hand-over), and `demiurge`. Any other key fails to load.

The machine config names files on the machine, and the manifest names files in the repository:

- In `~/.config/egregore/config.toml`, every path starts with `~/` or `/`. The machine's table applies to the role in every project the machine runs.
- In `.agents/egregore.toml`, every path is relative to the repository root, which is the agent's worktree. The manifest is checked in, so a `~/` or `/` path there would name a file that only one machine has. Such a path fails to load, and `egregore config migrate` moves it to the machine config.

```toml
# ~/.config/egregore/config.toml
[agents.implementation]
skills = ["~/.agents/skills"]                     # a skill, or a directory of skills
exclude_skills = ["~/.agents/skills/truesight"]   # taken back out of what skills gives
context_files = ["~/.agents/build/AGENTS.md"]     # extra instruction files

[agents.implementation.antigravity]
hooks = "~/.agents/harnesses/antigravity/config/hooks.json"

[agents.implementation.pi]
extensions = ["~/.pi/agent/packages/memory"]
```

```toml
# .agents/egregore.toml
[agents.implementation]
skills = ["skills/prompting-models"]
commands = ["commands/mend.md"]                   # slash commands and prompt templates
# no_context = true                               # silences the "baseline only" warning

[agents.implementation.mcp_servers.linear]
url = "https://mcp.linear.app/mcp"         # or: command = ["npx", "-y", "server"], env = { KEY = "value" }

[agents.implementation.claude]
settings = { enabledPlugins = { "rust-analyzer-lsp@claude-plugins-official" = true } }

[agents.implementation.antigravity]
settings = { plugins = { swarm = { enabled = true } } }
```

A launch merges the role's two tables, with the manifest over the machine config:

- `skills`, `exclude_skills`, `commands`, `context_files`, and `pi.extensions` list the machine config's entries first, then the manifest's. An entry in both lists appears once.
- `mcp_servers` merge by server name. A manifest server replaces the machine config's server of the same name.
- `claude.settings` and `antigravity.settings` merge key by key, and the manifest's value wins. The manifest's `antigravity.hooks` replaces the machine config's.
- `no_context = true` in either table silences the warning.

- Skills, commands, context files, and MCP servers mean the same thing on every harness. Plugins and other harness-specific settings go in the harness's own sub-table.
- A `skills` entry is a skill directory holding `SKILL.md`, or a directory whose subdirectories holding `SKILL.md` are each a skill. `exclude_skills` entries take the same forms and remove those skills again. An exclusion written through a link matches the skill it resolves to. An exclusion in either table removes skills that either table gives. The baseline is always given.
- An exclusion that names no skill directory fails the launch, since a typo there would let the skill through. An exclusion may name a real skill that the role is not given, so a machine config exclusion aimed at one project's skill does nothing in other projects.
- A manifest exclusion is relative to the repository, like every manifest path. A project removes a machine config skill through a link inside the repository that points to it, or through `exclude_skills` in the machine config.
- An MCP server takes a `command` (with optional `env`) or a `url` (with optional `headers`), never both.
- A role whose tables are absent, or name nothing and leave `no_context` unset, is unconfigured. Its agents get the baseline alone, and the daemon logs a warning before each launch naming the project and the role. `no_context = true` silences it. `no_context` defaults to `false`.
- A path that does not exist fails the launch with an error naming the key and the path, instead of launching the agent with less than its role asks for. `egregore diagnose` warns about missing paths and unconfigured roles ahead of time.

## The baseline

Every agent receives these, whatever the manifest says:

- **Skills:** `mending`, plus every skill Egregore's own prompts tell an agent to follow and every skill those name in turn: `implementation-flow`, `commit-standards`, `pr-authoring`, `issue-authoring`, `branch-standards`, `humanize`, and `humanize-technical`. They are compiled into the `egregore` binary from `skills/`, so every machine and managed repository gets the same copy. A unit test fails when an engine prompt names a skill in `skills/` that the baseline lacks.
- **The repository's own instruction file:** `AGENTS.md` or `CLAUDE.md` from the worktree root, both when both exist, given under the name the harness reads.
- **Herdr instructions:** the agent's terminal name, which `hc send` addresses, and how to start, wait for, and clean up sub-agents with `hc`. When one of the user's hooks already gives them (a hook command mentioning `herdr`), Egregore leaves them out so the agent does not get them twice.
- **The machine user's general settings:** permissions, auto-mode rules, environment variables, model and effort, interface settings, and every hook. Plugins, skills, MCP servers, and context files are not general settings and come only from the manifest.
- **On claude:** `attribution = { commit = "", pr = "" }`, so Claude Code adds no `Co-Authored-By` trailer, and `autoMemoryEnabled = false`, because auto memory loads the user's `MEMORY.md` files into context.

Skills a harness ships inside its own binary, such as Claude Code's `code-review` or `simplify`, are not the machine's or the repository's and stay present.

## Which manifest configures the demiurge

The demiurge serves every project of a pass and runs in the daemon's directory. It reads `[agents.demiurge]` from the machine config and from the manifest of the project whose checkout holds that directory. Outside every project, such as `egregore daemon run --all` from elsewhere, it gets the machine config's `[agents.demiurge]` alone.

## Where environments live

`$XDG_STATE_HOME/egregore/environments/<owner>__<repo>/<role>/<harness>/<digest>/`, or `~/.local/state/...` when `XDG_STATE_HOME` is unset. Egregore builds it before every launch in a staging directory and names it by a digest of what it holds. Launches with the same manifest and user settings share one directory, and once a directory is written nothing changes it. When the manifest or the user's settings change, the next launch gets a new directory, and agents already running keep theirs. Egregore does not delete old directories, since a long-lived agent such as the demiurge may still be reading one. Skills, commands, and context files are copied, not linked, so a harness cannot follow a link back to the rest of a user directory.

## How each harness is given its environment

| Harness | How it starts | What the environment directory holds |
|---|---|---|
| `claude` | `--setting-sources ""` (no user, project, or local settings), `--settings <env>/settings.json`, `--plugin-dir <env>/plugin`, `--strict-mcp-config --mcp-config <env>/mcp.json`, `--append-system-prompt-file <env>/context.md` | `plugin/` (a plugin named `egregore` with `skills/` and `commands/`), `settings.json` (the user's settings without `enabledPlugins`, `extraKnownMarketplaces`, and `pluginConfigs`, under the role's `settings`), `mcp.json`, and `context.md` (Herdr instructions, the repository's instruction files, then the role's context files, each under a heading naming its source) |
| `antigravity` | `env ANTIGRAVITY_CONFIG_REL_DIR=<env> agy ...` | A copy of `~/.gemini`: `AGENTS.md` (Herdr instructions, the role's context files, and the repository's `CLAUDE.md` when it has no `AGENTS.md`, since agy reads the workspace's `AGENTS.md` itself), `config/skills/` (commands become skills named after their file), `config/mcp_config.json`, `config/hooks.json` (the user's hooks with the role's `hooks` file merged in), `config/config.json` (the user's without `plugins`, under the role's `settings`). Every other entry links back to `~/.gemini`, so sign-in and history carry over |
| `pi` | `--agent-dir <env>`, `--no-skills` with one `--skill` per skill, `--no-context-files`, `--append-system-prompt <env>/context.md`, `--no-prompt-templates` (with `--prompt-template <env>/prompts` when the role names commands), `--no-mcp` when it names no MCP server, and `-e` per role extension | `skills/`, `prompts/`, `mcp.json`, and `context.md`. Every other entry, including `auth.json`, `models.json`, `settings.json`, and the user's packages and extensions, links back to pi's agent directory. pi's hooks are extensions, so the user's packages stay; the skills and prompt templates they bundle are cut by `--no-skills` and `--no-prompt-templates` |

Every environment also carries the [[Secret guard]]: a `PreToolUse` hook with `disableAllHooks: false` in claude's `settings.json`, the named hook `egregore-secret-guard` in agy's `config/hooks.json`, and `secret-guard.ts` loaded with `-e` and `--egregore-bin` on pi. A role's settings cannot remove it.

Claude Code namespaces plugin skills, so an agent sees `egregore:implementation-flow`. It still resolves a prompt's "Follow `implementation-flow`" to it.

## See also

- [[Project manifest]]
- [[Harnesses]]
- [[Shared skills]]
- [[Daemon log and console]]
- [[Demiurge configuration]]
- [[Secret guard]]
