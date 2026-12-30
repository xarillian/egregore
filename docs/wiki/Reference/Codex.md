---
summary: How Codex behaves under Egregore's guards and sandbox, measured on version 0.180.0, and what a Codex harness must set.
tags: [egregore/reference]
---
# Codex

Egregore starts no agent on Codex yet. This note records what a Codex harness has to deal with: which tool calls a `PreToolUse` hook can refuse, whether Codex runs in the [[Servitor sandbox]], and what it reports. Everything here is about `codex-cli` 0.180.0, checked on 2026-12-29 with a ChatGPT sign-in on the free plan. Check it again before you rely on it for another version.

## Recommendation

Codex can be a servitor and an archon, if every launch meets the conditions below. With Codex's defaults it can be neither. An agent can type commands into an open terminal session that no hook sees, and a hook that fails lets the call run.

One real turn ran under the archon's sandbox flags with conditions 1, 3, 4, and 5 in place, and with a `config.toml` that tried to undo condition 1. The guard refused its call, and the account's tools and web search were gone. The servitor's flags were tried with the parts of these conditions, not with all of them at once.

1. **Managed requirements.** Mount this file as `/etc/codex/requirements.toml`. Neither the agent's `config.toml` nor a repository's `.codex/config.toml` can override it, and its hooks need no trust record.

	```toml
	allow_managed_hooks_only = true
	allowed_web_search_modes = ["disabled"]

	[features]
	hooks = true
	unified_exec_tty = false
	apps = false
	plugins = false
	remote_plugin = false
	tool_suggest = false

	[hooks]
	managed_dir = "/path/to/hooks"

	[[hooks.PreToolUse]]
	[[hooks.PreToolUse.hooks]]
	type = "command"
	command = "egregore hook ..."
	onFailure = "block"
	timeout = 30
	```

	- `allow_managed_hooks_only` skips every other hook, so all of Egregore's hooks go in this file.
	- The four features from `apps` to `tool_suggest` remove tools that the ChatGPT account adds to a session.
	- The host has no `/etc/codex`. Put the file in `<dir>/codex/`, and replace the sandbox's `--ro-bind /etc /etc` with `--overlay-src /etc --overlay-src <dir> --ro-overlay /etc`. Do not use `--tmp-overlay`. It makes `/etc` writable, so an agent could add an `/etc/ld.so.preload` that changes the hook's own process.
2. **Hook output.** To let a call run, the hook exits with code 0 and prints nothing or `{}`. An explicit `allow` counts as a failed hook, and `onFailure = "block"` then refuses every call. Plain text with exit code 0 lets the call run. The guard also reads file paths out of the patch text, because `apply_patch` has no path field.
3. **Project and approvals.** In the launch's `config.toml`, set `trust_level = "untrusted"` for the checkout, `sandbox_mode = "danger-full-access"`, and `approval_policy = "never"`. Without the trust entry, `codex app-server` trusts the project by itself. Without the policy, Codex asks for approval of commands in an untrusted project, and no one answers. Codex does not read the `AGENTS.md` of an untrusted project, so put the instructions in `$CODEX_HOME/AGENTS.md`.
4. **Read-only configuration.** Mount the launch's `config.toml` read-only over the writable `CODEX_HOME`. Otherwise the agent can change condition 3 for its next launch or resume.
5. **Sign-in directory.** Mount the directory that holds `auth.json` writable, never the file alone. The archon sandbox mounts each sign-in file alone and read-only today. If the directory is `~/.codex`, mount everything that the host's Codex runs or loads read-only over it, above all `packages/`. See [[#Sign-in]].

## How each answer was found

Each answer carries one of these labels:

- **Ran** means that the call was made on this version and the result observed.
- **Docs** means OpenAI's documentation, and **Source** means the [source at tag `rust-v0.180.0`](https://github.com/openai/codex/tree/rust-v0.180.0/codex-rs).
- **Inferred** means a conclusion that nothing above shows directly.

Four turns used the ChatGPT plan. Every other run used a scripted server on `127.0.0.1` that answers in the format of the Responses API, so that each tool call was exact and repeatable. The server was set as a custom provider:

```toml
model_provider = "scripted"

[model_providers.scripted]
name = "scripted"
base_url = "http://127.0.0.1:18765"
wire_api = "responses"
requires_openai_auth = false
```

Each run started `codex exec --json -s danger-full-access --dangerously-bypass-hook-trust <prompt>` inside `bwrap`, in a scratch git worktree with a scratch `CODEX_HOME`. The hook refused every call whose input held a marker word, with exit code 2 and a reason on stderr. A call counts as refused when the hook's log holds it and the file it would write does not exist.

## Ways to run a command or write a file

The models of this account run in code mode. The model sends one `exec` call that holds JavaScript, and the script calls the tools below as `tools.<name>`. Hooks fire on each nested call.

| Way | Hook refuses it | What the hook sees | How it was found |
|---|---|---|---|
| Shell command (`exec_command`), also several in parallel | Yes | `Bash`, with `tool_input.command` | Ran, from code mode and as a direct call |
| **Input to an open terminal session (`write_stdin`)** | **No** | Nothing. It saw only the `bash --norc` that opened the session | Ran, both forms. The input wrote the file. Source: `write_stdin.rs` opts out of `PreToolUse` |
| Input to a session without a terminal | Not needed | Only the command that opened it | Ran. The process gets end of file at once, so there is nothing to write to |
| `apply_patch` | Yes | `apply_patch`, with the patch text in `tool_input.command` | Ran, both forms |
| `apply_patch` as a heredoc in a shell command | Yes | `Bash` | Ran. Source: a call that passes as `Bash` is checked again as `apply_patch` |
| MCP tool | Yes | `mcp__<server>__<tool>` | Ran, both forms |
| MCP tool called by an MCP Apps widget | No | Nothing | [Docs](https://developers.openai.com/codex/hooks) |
| Subagent (`spawn_agent`) | Yes | `spawn_agent`. The same hooks refuse the subagent's own calls | Ran |
| Web search on this account's models (`web.run`) | Yes | `webrun` | Ran against the scripted server. The search itself runs at OpenAI |
| Hosted web search on other models | No | Nothing | [Docs](https://developers.openai.com/codex/hooks) and Source. It writes no file, but the query leaves the machine unchecked |
| Reading an image or an MCP resource | Yes | `view_image`, `read_mcp_resource` | Ran |
| Image generation | Yes | The tool's name | Source only |
| The `exec` script itself, and `wait` | No | Nothing | Ran. The script has no `process`, `require`, `fetch`, or `import`, so it can act only through the tools above |

A script that has yielded keeps running after `Stop`. In one run it ran a shell command after the `stop` hook had run. `PreToolUse` still saw the command, but a check at `Stop` does not cover what it wrote.

## When the hook fails

By default Codex goes on when a hook fails. `onFailure = "block"` on the hook changes this. The field is in the source and not in the hooks documentation, so a release may change it without notice.

| The hook | Default | `onFailure = "block"` |
|---|---|---|
| Refuses correctly | Refused | Refused |
| Exits with code 1, or with code 2 and an empty stderr | Runs | Refused |
| Times out, or is killed | Runs | Refused |
| Prints malformed JSON, `continue: false`, or `permissionDecision: "ask"` | Runs | Refused |
| Prints `permissionDecision: "allow"` or `decision: "approve"` | Runs | **Refused** |
| Prints nothing or `{}`, with exit code 0 | Runs | Runs |
| Does not exist | Runs | Refused |
| **Exits with code 0 and prints plain text** | Runs | **Runs** |
| Is not trusted | Skipped without a message, and the call runs | Not run |

All of these ran, except the last cell and the defaults for `approve`, `{}`, and no output. The default timeout is 600 seconds ([Docs](https://developers.openai.com/codex/hooks)).

A hook in `hooks.json` needs a trust record:

- `codex exec` accepts `--dangerously-bypass-hook-trust`.
- `codex app-server` ignores that flag when it comes before the subcommand. The hooks did not run, and nothing said so.
- A `trusted_hash` under `[hooks.state."<key>"]` in `config.toml` works on `codex app-server`. The method `hooks/list` returns each key and hash.
- Hooks in `requirements.toml` ran on both commands without a flag or a record.

## Settings that close the ways a hook misses

| Way | Setting | Result |
|---|---|---|
| `write_stdin` | `unified_exec_tty = false` under `[features]` | Ran. A command that asks for a terminal fails, so no session accepts input. The setting is not in the configuration reference |
| `write_stdin` | `unified_exec = false` | Ran. A user's `config.toml` has no effect. In `requirements.toml` it removes `write_stdin`. Source: each command then gets a time limit of 10 seconds, unless the model asks for more |
| `write_stdin` | `write_stdin_approval = true` | Ran. No effect with `danger-full-access` |
| Web search | `web_search = "disabled"`, or `allowed_web_search_modes = ["disabled"]` in `requirements.toml` | Ran. `web.run` is gone, also when `config.toml` asks for `live` |
| Account apps and plugins | The four features in the recommendation | Ran with the sign-in. The tools are gone |
| Subagents | `enabled = false` under `[agents]` | Ran. The tools are gone. `features.multi_agent = false` does not remove them |
| MCP Apps widgets | `enable_mcp_apps` under `[features]` | Source: it is `false` by default. Not tried |

### What a repository can change

If Codex trusts the project, the worktree's `.codex/config.toml` can set `hooks = false` and turn terminals on again. Both ran, and no hook fired. An agent that may write its worktree can prepare this for the next launch.

- `requirements.toml` held against such a file, for the hooks and for terminals. The flags `--enable hooks --disable unified_exec_tty` held too. So did `trust_level = "untrusted"`.
- `codex app-server` writes `trust_level = "trusted"` for a project that has no entry, when a thread starts with `danger-full-access`. A read-only `config.toml` does not prevent this, because the thread then trusts the project in memory. Both ran.
- In a linked worktree, Codex takes project hooks from the main checkout's `.codex/`, not from the worktree. A `SessionStart` command there ran when the project was trusted.
- A change to `hooks.json` during a session had no effect on that session.

## Other hooks Egregore uses

- **`stop`.** `decision: "block"` made Codex continue with a new request.
- **`filter`.** A `PostToolUse` hook cannot rewrite output. `decision: "block"` replaces it with the reason, which reaches the script as a rejected promise. `continue: false` left the full output in the script, although [the documentation](https://developers.openai.com/codex/hooks) says that Codex uses the hook's feedback instead.

## In the servitor sandbox

Codex signed in and completed turns inside `bwrap` with the servitor's flags and `sandbox_mode = "danger-full-access"`. A turn from a separate `CODEX_HOME`, with the guard in `requirements.toml`, wrote one file and was refused the other. A new process then resumed that session and named both files. One more turn ran with the flags of an archon's `workspace` profile, with the sign-in directory mounted writable. An archon with no network cannot reach the model.

| Path | Access | Why |
|---|---|---|
| `~/.local/bin/codex` | Read | A link into `~/.codex/packages` |
| `~/.codex/packages` | Read | The program |
| `auth.json` and its directory | Write | The sign-in |
| `$CODEX_HOME`, `~/.codex` by default | Write | See the list below |
| `/etc`, `/run/systemd/resolve`, and the network | Read | Names, certificates, and OpenAI's API. The servitor sandbox has them |

The servitor sandbox does not mount `~/.codex` today. The runs wrote these paths in `$CODEX_HOME`:

- `sessions/`, `cache/`, `plugins/`, `skills/`, and `tmp/`.
- `models_cache.json` and `installation_id`.
- The databases `goals_1`, `logs_2`, `memories_1`, `queue_1`, `state_5`, `thread_history_1`, and `turn_metadata_1`, each `.sqlite` with its `-wal` and `-shm` files.
- `config.toml`, when `codex app-server` trusts a project.

If `$CODEX_HOME` is under `/tmp`, Codex warns that it cannot create its helper programs and continues.

### Sign-in

A separate `CODEX_HOME` works without a second copy of the sign-in, for launches that share it. Its `auth.json` is a symbolic link to `~/.codex/auth.json`, and `~/.codex` is mounted writable. Codex signed in, and it wrote nothing to `~/.codex` in those runs.

Do not mount `auth.json` as a single file, and do not mount it read-only. When Codex renews the sign-in, it gets the new token first and then replaces the file with a rename ([Source](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/login/src/auth/storage.rs)). A rename onto a file that is itself a mount fails with `Device or resource busy`, which ran with a stand-in file. Inferred: the new token is then lost, the old one is spent, and the maintainer has to sign in again. Codex renews when the access token is about to expire. If the token names no expiry, it renews 8 days after the last renewal.

Two risks remain with a shared `~/.codex`:

- **The host's Codex.** `~/.local/bin/codex` links into `~/.codex/packages`. An agent that can write there can replace the program that the maintainer runs outside the sandbox. Read-only mounts over `packages/` and `config.toml` worked in the archon run. `hooks.json`, `AGENTS.md`, `skills/`, and `plugins/` need the same.
- **Renewal by two agents.** Codex does not hold its file lock during the network request ([Source](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/login/src/auth/storage_commit.rs)). Inferred: two agents can renew with the same token, and OpenAI may refuse the second.

A directory that holds only `auth.json` and its lock removes the first risk. The maintainer creates it once with a second `codex login`, so it is a sign-in of its own and not a copy. It was not tried, because this research was not allowed to sign in.

## Transcript

Codex writes one JSON object per line to `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl`. Hooks receive the path as `transcript_path`. A resumed session appends to the same file, and a subagent has its own. All of this ran. Each line has `timestamp`, `ordinal`, `type`, and `payload`.

| What | `type` and `payload.type` | Fields in `payload` |
|---|---|---|
| Session | `session_meta` | `id`, `session_id`, `cwd`, `cli_version`, `source`, `git`. A subagent also has `parent_thread_id` |
| Model of a turn | `turn_context` | `turn_id`, `model`, `approval_policy`, `sandbox_policy` |
| Message to or from the model | `response_item`, `message` | `role`, `content[].text`. Instructions and hook context are messages too |
| What the user and the agent said | `event_msg`, `item_completed` | `item.type` of `UserMessage` or `AgentMessage`, `item.content[].text` |
| Shell command | `event_msg`, `item_completed` | `item.type` of `CommandExecution`, `item.command`, `item.aggregated_output`, `item.status` |
| Tool call in code mode | `response_item`, `custom_tool_call` | `call_id`, `name` of `exec`, `input` with the JavaScript |
| Its result | `response_item`, `custom_tool_call_output` | `call_id`, `output` |
| Reasoning | `response_item`, `reasoning` | `summary`, `encrypted_content`. The text is not readable |
| Tokens of one request | `token_usage_record` | `response_id`, `model`, `usage`, `turn_token_usage`, `thread_token_usage` |
| Tokens and limits | `event_msg`, `token_count` | `info.last_token_usage`, `info.total_token_usage`, `info.model_context_window`, `rate_limits` |
| End of a turn | `event_msg`, `task_complete` | `turn_id`, `last_agent_message`, `duration_ms` |

- Each `usage` has `input_tokens`, `cached_input_tokens`, `cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens`, and `total_tokens`. The cached tokens are part of `input_tokens`, and the reasoning tokens are part of `output_tokens`.
- A call that a hook refused has no `CommandExecution` item. The refusal is in the `exec` call's output.

## App server

`codex app-server` exchanges JSON messages over stdio, one per line. All of these ran. The first message is `initialize` with `clientInfo`, and the client then sends `initialized`. [OpenAI's reference](https://developers.openai.com/codex/app-server) lists every method.

| Request | Result |
|---|---|
| `thread/start` | `thread` with `id`, `path` of the transcript, `status`, and `turns`. Beside it are `model`, `cwd`, `approvalPolicy`, `sandbox`, and `instructionSources` |
| `turn/start` | At once, `turn` with `id` and `status: "inProgress"`. The rest comes as notifications |
| `thread/resume` | The fields of `thread/start`, with the earlier turns and their items in `thread.turns`. Codex marks this full history as deprecated in favour of `excludeTurns: true` and `thread/turns/list` |
| `model/list` | `data[]` with `model`, `displayName`, `hidden`, `isDefault`, `supportedReasoningEfforts`, and `defaultReasoningEffort`. It has no context window |
| `account/rateLimits/read` | `rateLimits` and `rateLimitsByLimitId`, each limit with `primary` and `secondary`, `planType`, and `rateLimitReachedType`. Beside them are `ordinaryUsageAllowed` and `accountId` |

A turn sends these notifications, in this order:

1. `turn/started`.
2. `item/started` and `item/completed` for each item. The types seen are `userMessage`, `reasoning`, `commandExecution`, `fileChange`, and `agentMessage`. A hook adds `hook/started` and `hook/completed`.
3. `thread/tokenUsage/updated` and `account/rateLimits/updated` after each request to the model. The first has `modelContextWindow`.
4. `turn/completed`, with `turn.status` and `turn.error`.

### Usage limits

`account/rateLimits/read` and `model/list` answer without a turn. A window has `usedPercent`, `windowDurationMins`, and `resetsAt` in Unix seconds. The free plan has one window of 43,200 minutes, which is 30 days, and no `secondary`. The reading was 0% before the first turn and in the last one, so these turns do not show how much work the plan allows.

A scripted reply with status 429 and `usage_limit_reached` made `codex exec` print `turn.failed` and exit with code 1. The reset time was only in the text of the message, so read `resetsAt` from the app server. The app server names the error `usageLimitExceeded` ([Docs](https://developers.openai.com/codex/app-server)).

## Open questions

- **Codex's own terminal interface.** Every run used `codex exec` or `codex app-server`. Whether the interface stops at a prompt for trust or for hook review inside a Herdr terminal was not tried.
- **Renewing the sign-in through the link.** The sign-in was new, so no run renewed it. The source follows the link and locks beside the real file. What happens when two agents renew at once is also open.
- **Hosted web search and image generation.** They run at OpenAI and were not tried, because they use the plan.
- **A real plan limit.** The plan did not reach its limit.
- **A whole role.** No run did a spec, an implementation, or an archon's wake. The runs show that the guards and the sandbox hold, not how well the models work.

## See also

- [[Harnesses]]
- [[Secret guard]]
- [[Servitor sandbox]]
- [[Agent environments]]
- [[Harness transcripts]]
- [[hook]]
