---
summary: What each agent role receives, the baseline skills and tool limits of each role, and how each harness is given its environment.
tags: [egregore/configuration]
---
# Agent environments

Egregore chooses what each agent it launches sees. An agent gets its role's baseline, plus what its role's `[agents.<role>]` tables in the machine config and in `.agents/egregore.toml` name, and nothing else the machine has installed. Each harness starts with its own discovery turned off and is pointed at a directory Egregore writes for the launch. For skills, commands, context files, plugins, and MCP servers, the tables are an allowlist: anything not in them is absent, and a skill outside them is absent by name and description too.

A role gets no MCP server unless its tables name one. `user_mcp_servers` names servers the user set up for the harness, which reach the agent signed in as the user is, so an agent reaches a Linear MCP server the user signed in to without signing in again. `mcp_servers` defines servers the machine does not have. On claude, the connectors of the user's claude.ai account are off on every launch. A role that needs a connector such as Figma names a server of that kind from `~/.claude.json`, which the maintainer adds there once, as `linear` is today.

The maintainer chose the default of no servers on 2026-12-17 (#428): "let's leave it fully configurable. It can stay defaulting none, then based on the project we can add MCPs to any role." It replaces, for the `spec`, `implementation`, and `aeon` roles, the passthrough with exclusion the maintainer chose on 2026-12-10 in #306. The maintainer chose the `~/.claude.json` route for connectors on 2026-12-17, in decision 13 in the daemon's interface.

Known gap: MCP servers sign in as the maintainer on every machine, including one with `identity = "servitor"`. An agent there acts in Linear as the maintainer, not as the servitor's Linear app. The planned fix gives only the `linear` server the servitor's credentials, through a Claude Code `headersHelper` that runs `egregore token --mcp-headers`. Egregore does not do this yet.

## The tables

Both files take one optional table per role. The roles are the ones the daemon launches: `spec`, `implementation` (which also covers CI repair, conflict hand-over, and comment hand-over), `reviewer` (see [[Adversarial review]]), and `aeon`. The machine config also takes the name of an [[Archons|archon]]. Any other key fails to load.

The machine config names files on the machine, and the manifest names files in the repository:

- In `~/.config/egregore/config.toml`, every path starts with `~/` or `/`. The machine's table applies to the role in every project the machine runs. A table under `[projects."owner/repo".agents.<role>]` applies to the role in that project alone, so a person can give their own skills to one project without changing a file that others share.
- In `.agents/egregore.toml`, every path is relative to the repository root, which is the agent's worktree. The manifest is checked in, so a `~/` or `/` path there would name a file that only one machine has. Such a path fails to load, and `egregore config migrate` moves it to the machine config.

```toml
# ~/.config/egregore/config.toml
[agents.implementation]
skills = ["~/dotfiles/skills"]                    # a skill, or a directory of skills
exclude_skills = ["~/dotfiles/skills/truesight"]  # taken back out of what skills gives
context_files = ["~/dotfiles/AGENTS.md"]          # extra instruction files
user_mcp_servers = ["linear"]                     # a server from the user's own setup this role gets

[agents.implementation.antigravity]
hooks = "~/dotfiles/antigravity/hooks.json"

[agents.implementation.pi]
extensions = ["~/dotfiles/pi/packages/footer"]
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

A launch merges the role's tables: first `[agents.<role>]` of the machine config, then the machine config's table for the project, and then the manifest's. Below, the machine config stands for the first two, merged by the same rules:

- `skills`, `exclude_skills`, `commands`, `context_files`, `user_mcp_servers`, and `pi.extensions` list the machine config's entries first, then the manifest's. An entry in both lists appears once.
- `mcp_servers` merge by server name. A manifest server replaces the machine config's server of the same name.
- `claude.settings` and `antigravity.settings` merge key by key, and the manifest's value wins. The manifest's `antigravity.hooks` replaces the machine config's.
- `no_context = true` in either table silences the warning.
- `model_attribution` takes the manifest's value when the manifest sets one, and the machine config's otherwise.

The machine config takes no `[defaults.agents]`, since its `[agents.<role>]` tables already add to every project's. See [[Machine config#Defaults for every project]].

- Skills, commands, context files, and MCP servers mean the same thing on every harness. Plugins and other harness-specific settings go in the harness's own sub-table.
- A `skills` entry is a skill directory holding `SKILL.md`, or a directory whose subdirectories holding `SKILL.md` are each a skill. `exclude_skills` entries take the same forms and remove those skills again. An exclusion written through a link matches the skill it resolves to. An exclusion in either table removes skills that either table gives. The role's baseline is always given.
- An exclusion that names no skill directory fails the launch, since a typo there would let the skill through. An exclusion may name a real skill that the role is not given, so a machine config exclusion aimed at one project's skill does nothing in other projects.
- A manifest exclusion is relative to the repository, like every manifest path. A project removes a machine config skill through a link inside the repository that points to it, or through `exclude_skills` in the machine config.
- An MCP server takes a `command` (with optional `env`) or a `url` (with optional `headers`), never both.
- `user_mcp_servers` names servers as the harness's own config file names them in its top-level `mcpServers`: `~/.claude.json` on claude, where a server added with `claude mcp add --scope user` sits (the default local scope keeps a server under one project's entry, which Egregore does not read), `~/.gemini/config/mcp_config.json` on agy, and `mcp.json` in pi's agent directory. Egregore copies each named entry unchanged and under the same name, since the harness finds the user's stored sign-in for a server by its name.
- A `user_mcp_servers` name that the harness's config file lacks fails the launch with an error naming the role, the server, and the file, since a typo there would leave the role without the server. A role whose harness pool mixes harnesses needs the server in each harness's file, or a definition in `mcp_servers`.
- A server that `mcp_servers` defines replaces the `user_mcp_servers` server of the same name, and the harness's file then need not hold it.
- `exclude_mcp_servers` is gone. A file that still sets it fails to load, and `egregore config migrate` deletes it from every role table.
- A role whose tables are absent, or name nothing and leave `no_context` unset, is unconfigured. Its agents get the role's baseline alone, and the daemon logs a warning before each launch naming the project and the role. `no_context = true` silences it. `no_context` defaults to `false`.
- A path that does not exist fails the launch with an error naming the key and the path, instead of launching the agent with less than its role asks for. `egregore diagnose` warns about missing paths and unconfigured roles ahead of time.

## Model attribution

`model_attribution = true` allows an agent's commits and pull request descriptions to carry model attribution. The key is off by default. Model attribution is a "Generated by" or "Generated with" line, or a `Co-Authored-By:` trailer that names a model, its vendor, or a coding agent. A trailer that credits a person passes whether the key is on or off.

The key does not cover comments. An agent signs those with the `comment-signature` [[Templates#Comment signature|template]], which names the model whether the key is on or off.

```toml
[agents.implementation]
model_attribution = true
```

Each agent reads the key from its own table. An archon takes it from `[agents.<name>]` in the machine config. A role whose tables set only this key is still unconfigured, since the key gives the agent no context.

While the key is off, two things apply:

- The launch wrapper configures a git hook that runs `egregore hook commit-attribution` on `commit-msg`. Git runs the hook in every repository, beside the repository's own hooks. When a message carries attribution, git creates no commit, and the refusal names each line. See [[hook]].
- On claude, Egregore blanks Claude Code's own `attribution`. agy and pi add no trailer of their own.

The git hook is what enforces the key, and it has limits:

- It needs git 2.54, which `egregore diagnose` checks.
- `git commit --no-verify`, `git cherry-pick`, and `git commit-tree` skip it, and an agent can unset the variables that configure it. [[triage review]] still holds a pull request that carries such a commit, unless the pull request body has the model attribution marker.
- `hc run` does not pass the environment on, so a subagent that an agent starts in another terminal gets no hook.

A change to the key takes effect at the agent's next launch. See [[file and open]] and [[triage review#Model attribution marker]] for how a pull request carries the setting.

## The baseline

Every agent receives these, whatever the manifest says. The skills and the tool limit depend on the role.

- **Skills:** `mending`, plus every skill the role's own prompts tell it to follow and every skill those name in turn. They are compiled into the `egregore` binary from `skills/`, so every machine and managed repository gets the same copy.

  | Role | Baseline skills |
  |---|---|
  | `spec` | `mending`, `issue-authoring` |
  | `implementation` | `mending`, `implementation-flow`, `commit-standards`, `pr-authoring`, `issue-authoring`, `branch-standards`, `humanize`, `humanize-technical` |
  | `reviewer` | `mending`, `issue-authoring` |
  | `aeon` | `mending`, `issue-authoring` |

  The spec prompt names no skill. `mending` names `issue-authoring`, so every role gets both. The aeon prompt names `issue-authoring`. The implementation prompts name `implementation-flow`, `commit-standards`, and `pr-authoring`, which name the rest. A unit test maps every prompt file in the workspace to the roles that read it, and fails when a role's baseline differs from the skills its own prompts reach, or when a prompt file belongs to no role. A spec agent or the aeon gets `humanize` or another skill only when its role's tables name it.
- **Tool limit:** the spec agent writes a spec, not code, so it starts without the built-in tools that edit a file in place. It keeps the tools that write a whole file and run commands, which it needs to write the spec file and run `egregore spec submit`. A reviewer loses the same tools. Its copy of the change is read-only on every harness, so this only saves it failed attempts. The implementation agent and the aeon keep every built-in tool. What each harness allows:

  | Harness | How a tool is removed | What the spec agent and the reviewer lose |
  |---|---|---|
  | `claude` | `--disallowedTools` with bare tool names, which removes the tools from the model's context | `Edit` and `NotebookEdit`. `Write` and `Bash` stay |
  | `pi` | `--exclude-tools`, a comma-separated denylist | `edit`. `write` and `bash` stay |
  | `antigravity` | No launch flag removes a tool. A custom agent's `tools` frontmatter lists its tools, but a custom agent replaces the default agent's system prompt, and its effect on the built-in tools is not verified | Nothing. On agy only the skills shrink |
- **The repository's own instruction file:** `AGENTS.md` or `CLAUDE.md` from the worktree root, both when both exist, given under the name the harness reads.
- **Limits:** the CPU and memory limits that all agents share, and for an archon its other limits, under the heading `# From Egregore's limits`. A machine that cannot limit agents gives only the archon's other limits. See [[Usage optimization#What an agent hears about its limits]].
- **Herdr instructions:** the agent's terminal name, which `hc send` addresses, and how to start, wait for, and clean up sub-agents with `hc`. When one of the user's hooks already gives them (a hook command mentioning `herdr`, such as `egregore hook claude herdr`), Egregore leaves them out so the agent does not get them twice.
- **The machine user's general settings:** permissions, auto-mode rules, environment variables, model and effort, interface settings, and every hook. Plugins, skills, commands, and context files are not general settings. They come only from the role's tables in the machine config and the manifest, apart from the code intelligence plugins below, and so do MCP servers, as described above.
- **On claude:** `autoMemoryEnabled = false`, because auto memory loads the user's `MEMORY.md` files into context, and `disableClaudeAiConnectors = true` over the role's own settings, so no claude.ai account connector loads. Claude Code reads this key from the `--settings` file, which a live launch on 2026-12-17 confirmed. While [[#Model attribution|`model_attribution`]] is off, `attribution = { commit = "", pr = "" }` also goes over the role's own settings, so Claude Code adds no `Co-Authored-By` trailer. While the key is on, the user's or the role's `attribution` applies, or else Claude Code's default.

## Code intelligence plugins

On Claude Code, the `spec` and `implementation` roles get the code intelligence plugin of each language the repository uses. With it, an agent asks a language server for a definition or a file's symbols instead of searching text and reading whole files. The aeon gets none.

| Language | Files | Plugin |
| --- | --- | --- |
| Rust | `.rs` | `rust-analyzer-lsp@claude-plugins-official` |
| Go | `.go` | `gopls-lsp@claude-plugins-official` |
| Python | `.py`, `.pyi` | `pyright-lsp@claude-plugins-official` |

Egregore reads the languages when it builds the launch environment. It lists the worktree's files with `git ls-files --cached --others --exclude-standard`, which gives the files git tracks and the untracked files it does not ignore. A language is used when one of those files has one of its extensions, anywhere in the tree. Files git ignores, such as build output and virtual environments, do not count. A repository root that git cannot list gets no plugin. A machine without git fails the launch, as worktrees need git too. The git call drops `GIT_DIR`, `GIT_WORK_TREE`, and `GIT_INDEX_FILE`, so it reads the worktree and not a repository those variables name.

The plugins go into `enabledPlugins` before the role's own `claude.settings` merge in, and that merge goes entry by entry. A role turns one detected plugin off with `enabledPlugins = { "rust-analyzer-lsp@claude-plugins-official" = false }`, and the other detected plugins stay on. The maintainer decided this on 2026-12-17, in decision 17 on #425.

A machine that runs agents needs each plugin installed in Claude Code (`claude plugin list` lists it) and the plugin's language server on the login `PATH`: `rust-analyzer`, `gopls`, or `pyright`. Without them, the agent starts without the language server.

Skills a harness ships inside its own binary, such as Claude Code's `code-review` or `simplify`, are not the machine's or the repository's and stay present.

## Which manifest configures the aeon

The aeon serves every project of a pass and runs in the daemon's directory. It reads `[agents.aeon]` from the machine config and from the manifest of the project whose checkout holds that directory. Outside every project, such as `egregore daemon run --all` from elsewhere, it gets the machine config's `[agents.aeon]` alone.

## Where environments live

`$XDG_STATE_HOME/egregore/environments/<owner>__<repo>/<role>/<harness>/<digest>/`, or `~/.local/state/...` when `XDG_STATE_HOME` is unset. Egregore builds it before every launch in a staging directory and names it by a digest of what it holds. Launches with the same manifest and user settings share one directory, and egregore does not write to a directory that exists. An Antigravity agent outside the sandbox, such as the aeon, can still change it, because `agy` uses it as its own configuration directory. A later launch reuses a changed directory as it is (issue #970). When the manifest or the user's settings change, the next launch gets a new directory, and agents already running keep theirs. Egregore does not delete old directories, since a long-lived agent such as the aeon may still be reading one. Skills, commands, and context files are copied, not linked, so a harness cannot follow a link back to the rest of a user directory.

The MCP files (`mcp.json` on claude and pi, `config/mcp_config.json` on agy) hold copies of the user's servers the role names, including the credentials in their `env` and `headers`, so Egregore writes them owner-only, with mode 0600. Since old directories are never deleted, a copy of a token the user has since rotated stays in the directories written before the rotation until the user removes them.

## How each harness is given its environment

| Harness | How it starts | What the environment directory holds |
|---|---|---|
| `claude` | `--setting-sources ""` (no user, project, or local settings), `--settings <env>/settings.json`, `--plugin-dir <env>/plugin`, `--mcp-config <env>/mcp.json`, `--append-system-prompt-file <env>/context.md`, `--autocompact <context_limit>`, and `--disallowedTools` with the removed tools as one comma-joined word when the role loses any | `plugin/` (a plugin named `egregore` with `skills/` and `commands/`), `settings.json` (the user's settings without `enabledPlugins`, `extraKnownMarketplaces`, and `pluginConfigs`, under the role's `settings`, with `disableClaudeAiConnectors = true`), `mcp.json` (the user-scope servers from `~/.claude.json` that the role names, with the role's added. With the user setting source off, Claude Code would skip them otherwise), and `context.md` (Herdr instructions, the repository's instruction files, the role's context files, then the agent's limits, each under a heading naming its source) |
| `antigravity` | `env AGY_CLI_AUTO_COMPACT_OVERRIDE=<context_limit> agy --gemini_dir <env> --no-server ...` | A copy of `~/.gemini`: `AGENTS.md` (Herdr instructions, the role's context files, the agent's limits, and the repository's `CLAUDE.md` when it has no `AGENTS.md`, since agy reads the workspace's `AGENTS.md` itself, and the rendered aeon prompt under `# From Egregore` on aeon launches), `config/skills/` (commands become skills named after their file), `config/mcp_config.json` (the user's servers the role names, with the role's added), `config/hooks.json` (the user's hooks with the role's `hooks` file merged in), `config/config.json` (the user's without `plugins`, under the role's `settings`). Every other entry links back to `~/.gemini`, so sign-in and history carry over |
| `pi` | `--agent-dir <env>`, `--no-skills` with one `--skill` per skill, `--no-context-files`, `--append-system-prompt <env>/context.md`, `--no-prompt-templates` (with `--prompt-template <env>/prompts` when the role names commands), `--no-mcp` when the role gets no MCP server, `--exclude-tools` with the removed tools when the role loses any, and `-e` per role extension | `skills/`, `prompts/`, `mcp.json` (the user's servers the role names, with the role's added), and `context.md` (Herdr instructions, the repository's instruction files, the role's context files, the agent's limits, and the rendered aeon prompt under `# From Egregore` on aeon launches). Every other entry, including `auth.json`, `models.json`, `settings.json`, and the user's packages and extensions, links back to pi's agent directory. pi's hooks are extensions, so the user's packages stay; the skills and prompt templates they bundle are cut by `--no-skills` and `--no-prompt-templates` |

Every environment also carries egregore's own hooks, which [[hook]] describes. Spec and implementation agents work in task worktrees and run all five: `start` when the session starts, `guard` before each file edit, the [[Secret guard]] before each tool call, `filter` after each shell command, and `stop` when the agent finishes. A reviewer runs `start`, the secret guard, and `filter`, because it cannot write a file of the project and has no change to verify. An archon runs `start`, which only reports its session to the daemon, the secret guard, and `filter`. The aeon runs only the secret guard and `filter`. It runs in the maintainer's own checkout, where `start` would set `core.hooksPath`, and `guard` and `stop` are for agents working on a task branch. On claude the hooks are `SessionStart`, `PreToolUse`, `PostToolUse`, and `Stop` hooks in `settings.json`, with `disableAllHooks: false`. On agy they are the named hook `egregore` in `config/hooks.json`. On pi they are the extension `egregore-hooks.ts`, loaded with `-e`, `--egregore-bin`, and `--egregore-hooks`, which names the hooks the role runs. With `--egregore-compact-at`, the extension also compacts the session after a completed turn when context reaches that many tokens, and sends a continuation message once compaction completes. See [[Harnesses#Compaction]] for the value each agent gets. `guard` watches claude's `Edit`, `Write`, and `MultiEdit`, agy's `write_file`, `write_to_file`, `replace_file_content`, `multi_replace_file_content`, `create_file`, and `edit_file`, and pi's `edit` and `write`. `filter` watches claude's `Bash`, agy's `run_command`, and pi's `bash`. `stop` waits up to 30 minutes, since it runs the project's `verify_cmd`. On pi, `stop` sends its refusal back to the agent once, and the next stop lets the agent finish. A role's settings cannot remove the hooks. `commit-msg` and `preflight` are not harness hooks: `commit-msg` reads a commit message file, and `egregore pr open` runs `preflight`. The [[#Model attribution|model attribution]] check is a git hook, not a harness hook.

### How an Antigravity agent gets its hooks

Egregore starts `agy` with `--gemini_dir <env>`, which replaces `~/.gemini` for that process. `agy` then loads its hooks from `<env>/config/hooks.json` and does not read `~/.gemini/config/hooks.json`. Egregore reads the user's file, merges its content into the environment's, and never writes the user's file. A session that the user starts by hand has no `--gemini_dir`, so it runs with the user's own hooks only.

`--no-server` goes with the flag. When a shared `agy` server runs, a session that attaches to it uses the configuration of the server and loses the environment, hooks included.

`agy --help` does not list `--gemini_dir`. An `agy` release without the flag refuses to start, so egregore launches no agent without its hooks. `agy` updates itself, so run `egregore diagnose` when agents on Antigravity stop starting. Its `agy-hooks` check starts the installed `agy` in a new environment and fails when `agy` does not list egregore's hooks. The variable `ANTIGRAVITY_CONFIG_REL_DIR` is no alternative: `agy` 1.5.32, 1.6.5, and 1.6.6 ignored it.

An `agy` session that finds one mistake in its `hooks.json` refuses the whole file and runs none of the hooks in it, egregore's included. `agy --print /hooks` reads the file less strictly and still lists them, so the `agy-hooks` check cannot find such a mistake. Egregore therefore checks both files that it merges, the user's `~/.gemini/config/hooks.json` and the role's `antigravity.hooks`, before the agent starts. The launch fails when a session would refuse either one. The error names the file, the hook, the event, and what is wrong:

```text
agy refuses /home/me/hooks.json: `notify` holds a group at Stop[0], and agy groups only the handlers of PreToolUse and PostToolUse
```

A launch on claude or pi reads neither file, so it does not check them. `egregore diagnose` runs the same check. The rules are egregore's own copy of what `agy` 1.6.6 does, in `antigravity_hooks.rs`. When a later `agy` changes its rules, update that file.

On a new machine, sign in to `agy` and finish one conversation before you run agents on it. `agy` creates `~/.gemini/config/projects` in its first conversation. Without that directory, the environment has no link to it, and a servitor cannot create it because the sandbox mounts the environment read-only.

Claude Code namespaces plugin skills, so an agent sees `egregore:implementation-flow`. It still resolves a prompt's "Follow `implementation-flow`" to it.

## See also

- [[Project manifest]]
- [[Harnesses]]
- [[Shared skills]]
- [[Daemon log and console]]
- [[Aeon configuration]]
- [[Secret guard]]
- [[Adversarial review]]
