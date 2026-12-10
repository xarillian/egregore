---
summary: The pre-tool-use hook every launched agent runs, which refuses tool calls that would send a secret to a forge or tracker or print a credential.
tags: [egregore/architecture]
---
# Secret guard

Every agent Egregore launches, the demiurge included, runs `egregore hook <harness> secrets` before each tool call. The hook reads the call, applies the rules below, and refuses the call when one of them matches. A refused call never runs.

## Why it exists

On 2026-12-09 the demiurge ran `gh issue comment` with the words `egregore token` in Markdown backticks inside a double-quoted body. The shell ran the backticks as a command, and the comment went up holding a live GitHub App installation token. The token was never in the command text: the shell produced it while the command ran. A scan of the command text alone would not have caught it, so the guard also refuses command substitution in text bound for a forge, and refuses running credential commands where their output can be seen or sent.

## Rules

The hook checks these in order and stops at the first that matches.

1. **Credential commands** (`credential-command`). A shell command runs `egregore token`, `gh auth token`, or `security find-generic-password` with `-w`, anywhere in the command, including inside substitutions, `sh -c`, `bash -c`, `zsh -c`, and `eval`. The one allowed form is a command substitution that is the whole value of a variable assignment prefixing a command, such as `GH_TOKEN="$(egregore token)" gh pr edit 12 --body-file body.md`.
2. **Substitution in forge-bound text** (`substitution-in-forge-text`). The command writes to a forge or tracker and holds a `$( )` or backtick substitution the shell would run: in any argument, in a variable assignment, or in a heredoc whose delimiter is unquoted. Substitution inside single quotes, an escaped backtick, and the allowed credential prefix of rule 1 do not count. The refusal tells the agent to put the text in a file and pass the file.
3. **A secret in the call** (the `betterleaks` rule id). `betterleaks` finds a secret in the call's text. For a shell call that is the command line. For any other tool it is every string in the tool's input, so a `Write` body, an `Edit` replacement, and an MCP tool's arguments are all scanned.
4. **A secret in a sent file** (the `betterleaks` rule id). A forge-writing command names a file it sends and `betterleaks` finds a secret in it. Paths resolve against the agent's working directory. A file that does not exist is left alone, since the command fails on its own.
5. **No scanner** (`no-secret-scanner`). `betterleaks` is not installed, so rules 3 and 4 cannot run. A forge-writing command is refused with the install message. Any other call runs, so an agent on a machine without `betterleaks` can still work. `egregore diagnose` fails its `secret-scanner` check with the same message.

A command the guard cannot read, such as one with an unclosed quote or substitution, is refused as `unreadable-command`. The shell would reject it too.

The scan uses the arguments the memory log's [[Secret masking]] uses, from the shared `egregore-betterleaks` crate, so both find the same secrets.

## Forge-writing commands

A command writes to a forge or tracker when any command in it, including inside a pipeline, list, subshell, substitution, or `sh -c` string, is one of these:

| Program | When |
|---|---|
| `gh`, `glab` | Always, read commands included. Sorting their subcommands would be a moving target, and all a read command loses is the use of substitution |
| `egregore` | Subcommand `file`, `open`, `spec`, `ask`, `report`, or `resolve` |
| `curl`, `http`, `https`, `xh`, `xhs` | An argument is a URL on `github.com`, `api.github.com`, `uploads.github.com`, `gitlab.com`, `linear.app`, `api.linear.app`, or the project's `[forge].host` |

## Files a command sends

| Program | Files |
|---|---|
| `gh` | `--body-file`, `-F`, and `--notes-file`. On `gh api`, `--input` and `-F key=@file` |
| `glab` | `--description-file` |
| `egregore` | `--body-file` and `--file` |
| `curl` | `-d`, `--data`, `--data-binary`, `--data-raw`, `--data-ascii`, `--data-urlencode`, and `--json` with `@file`; `-T` and `--upload-file`; `-F name=@file` and `-F name=<file` |
| `http`, `xh` | `@file`, `field=@file`, and `field:=@file` |
| Any command in a forge-writing command | An input redirect `< file`, and the file arguments of `cat` |

`-` (stdin) is not a file. Text piped or redirected in from a heredoc is part of the command text and is scanned there.

## Refusals

Every refusal starts with "Refused by the secret guard" and names the rule: `credential-command`, `substitution-in-forge-text`, `no-secret-scanner`, `unreadable-command`, or the `betterleaks` rule id together with where it was found ("the command text", "the `Write` input", or the file name). A refusal never holds the matched text.

## Failing closed

Claude Code and agy run a tool call when its hook exits with an unexpected code or times out, so every failure inside the guard becomes a refusal: a payload that is not JSON, a payload that names no tool, a shell call with no command, a file that cannot be read, and a scanner that runs and fails. The hook waits up to 30 seconds. A scan takes about a twentieth of a second.

| Harness | Refusal | Allow |
|---|---|---|
| `claude` | Exit 2, the reason on stderr, which Claude Code shows the model | Exit 0 |
| `antigravity` | Exit 0 with `{"decision": "deny", "reason": ...}` | Exit 0 with `{}`, which leaves agy's own permission checks in force. An explicit `allow` would skip them |
| `pi` | The extension blocks the call with the hook's stderr as the reason | The extension returns nothing |

## How each harness is given it

The guard names the running `egregore` binary by absolute path, so an agent's `PATH` cannot change which binary checks it.

- **claude**: the launch passes one `--settings` JSON holding a `PreToolUse` hook with matcher `*` and `disableAllHooks: false`. Settings passed by flag outrank the user's and the repository's, and `disableAllHooks: false` keeps a repository's `.claude/settings.json` with `disableAllHooks: true` from switching the guard off; measured, without it that project setting does switch it off. The demiurge's settings carry the guard together with its `skillOverrides`. In code mode the hook fires on each shell call a `REPL` script makes, with `tool_name` `Bash`, so code-mode agents are covered.
- **pi**: the launch loads a second extension, `pi/secret-guard.ts` under Egregore's state directory, with `-e`, and passes `--egregore-bin <path>`. The extension sends each `tool_call` to `egregore hook pi secrets` on stdin, so a secret in the call never shows in `ps`. It blocks the call when the hook refuses, fails, or cannot start, and when the flag is missing.
- **antigravity**: agy has no per-launch hooks flag. Before each agy launch Egregore writes the named hook `egregore-secret-guard` into agy's global hooks file, `config/hooks.json` under `$ANTIGRAVITY_CONFIG_REL_DIR` (relative to `HOME`) or under `~/.gemini`. It leaves every other hook in that file in place, replaces a changed or disabled copy of its own, and writes the file in one rename. The global file also guards the maintainer's own agy sessions on that machine. A hooks file that is not a JSON object fails the launch rather than being overwritten.

A running agent keeps the wiring it launched with. An agent or demiurge launched before the guard existed is guarded only after `egregore update` and a relaunch.

## What it does not stop

The guard reads shell closely enough to find what a command runs and sends. It is not a sandbox.

- `wrap_with_identity` exports `GH_TOKEN` into every agent terminal when `[github_app]` is set, so `printenv GH_TOKEN` prints it without any credential command. Not exporting the token is #242's work.
- Text built at run time by a variable set in an earlier command, `xargs`, a script written to disk and then run, or an interpreter such as `python -c` can still reach a forge. A substitution anywhere in a forge-writing command is refused, which covers `B=$(x); gh ... --body "$B"` on one command line, but not the same split across two tool calls.
- A hook that hangs past its 30-second timeout fails open on claude and agy.
- `betterleaks` can flag text that only looks like a secret. The agent rephrases. An inline `gitleaks:allow` comment does not bypass the scan.

## See also

- [[hook]]
- [[Harnesses]]
- [[Secret masking]]
- [[token]]
- [[sync, diagnose, brief, tally]]
