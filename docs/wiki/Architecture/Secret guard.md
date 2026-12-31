---
summary: The pre-tool-use hook every launched agent runs, which refuses tool calls that would send a secret to a forge or tracker or print a credential.
tags: [egregore/architecture]
---
# Secret guard

Every agent Egregore launches, the aeon included, runs `egregore hook <harness> secrets` before each tool call. The hook reads the call, applies the rules below, and refuses the call when one of them matches. A refused call never runs.

## Why it exists

On 2026-12-09 the aeon ran `gh issue comment` with the words `egregore token` in Markdown backticks inside a double-quoted body. The shell ran the backticks as a command, and the comment went up holding a live GitHub App installation token. The token was never in the command text: the shell produced it while the command ran. A scan of the command text alone would not have caught it, so the guard also refuses command substitution in text bound for a forge, and refuses running credential commands where their output can be seen or sent.

## Rules

The hook checks these in order and stops at the first that matches.

1. **Credential commands** (`credential-command`). A shell command runs `egregore token`, `gh auth token`, `gh auth status --show-token`, `git credential fill`, `secret-tool lookup`, `op read`, `op inject`, `bw get`, `bw unlock`, or `security find-generic-password` or `find-internet-password` with `-w`, anywhere in the command: inside substitutions, behind a wrapper such as `timeout`, `env`, `sudo`, `nice`, or `xargs`, in a function body, after or between options, as in `git -C dir credential fill` and `gh auth --hostname github.com token`, as `cargo run --package egregore -- token`, and in a script handed to a shell by `-c`, `eval`, `env -S`, a heredoc, or a here-string. The one allowed form is a command substitution that is the whole value of a variable assignment prefixing `gh`, `glab`, `git`, or `egregore`, where the command runs no other script and never names the variable, such as `GH_TOKEN="$(egregore token)" gh pr edit 12 --body-file body.md`. `GH_TOKEN="$(egregore token)" printenv GH_TOKEN` is refused.
2. **Expansion in forge-bound text** (`substitution-in-forge-text`). The command writes to a forge or tracker and holds something the shell expands before it runs: a `$( )` or backtick substitution, a variable such as `$GH_TOKEN`, an unquoted `~`, or an unquoted `*` or `?` glob. It counts in any argument, redirect, or variable assignment, and in a heredoc whose delimiter is unquoted. Text inside single quotes, an escaped backtick, arithmetic `$(( ))` on literal numbers, and the allowed credential prefix of rule 1 do not count. The refusal tells the agent to put the text in a file and pass the file by its literal path, or to write the text in single quotes when the command takes no file, as with `egregore divine reply`. Variables count because a variable can hold a secret, so `--body "$GH_TOKEN"` would post the token if the agent had set `GH_TOKEN` itself.
3. **A directory change** (`directory-change-in-forge-command`). The command writes to a forge or tracker and runs `cd`, `pushd`, or `popd`, after which its relative paths no longer name the files the guard reads. The refusal tells the agent to run `cd` in a call of its own.
4. **A secret in the call** (the `betterleaks` rule id). `betterleaks` finds a secret in the call's text. For a shell call that is the command line. For any other tool it is every string in the tool's input, so a `Write` body, an `Edit` replacement, and an MCP tool's arguments are all scanned.
5. **A secret in a sent file** (the `betterleaks` rule id). A forge-writing command may send a file and `betterleaks` finds a secret in it. Paths resolve against the agent's working directory. A named file the guard cannot read is refused, since the shell may find it where the guard does not. A mentioned argument that names no readable file is passed over. Files are read as bytes, so binary uploads are scanned too.
6. **No scanner** (`no-secret-scanner`). `betterleaks` is not installed, so rules 4 and 5 cannot run. A forge-writing command is refused with the install message. Any other call runs, so an agent on a machine without `betterleaks` can still work. `egregore diagnose` fails its `secret-scanner` check with the same message.

A command the guard cannot read, such as one with an unclosed quote or substitution, is refused as `unreadable-command`. So is a command that nests subshells, substitutions, or scripts more than 64 deep, since reading it could overflow the stack, and a harness runs a command whose hook crashed.

The scan uses the arguments the memory log's [[Secret masking]] uses, from the shared `egregore-betterleaks` crate, so both find the same secrets.

## Forge-writing commands

The board counts as a tracker here. A command writes to a forge or tracker when any command in it, including inside a pipeline, list, subshell, substitution, or `sh -c` string, is one of these:

| Program | When |
|---|---|
| `gh`, `glab` | Always, read commands included. Sorting their subcommands would be a moving target, and all a read command loses is the use of substitution |
| `egregore` | Every subcommand that `SUBCOMMANDS_THAT_POST_NOTHING` in `secret_guard/forge.rs` does not name, also after `--config` or `--ledger`, and `egregore` without a subcommand. A `cargo run` that names `egregore` as its package, binary, or manifest counts as `egregore`. The guard checks a new subcommand until the list names it |
| `curl`, `http`, `https`, `xh`, `xhs` | An argument is a URL on `github.com`, `api.github.com`, `uploads.github.com`, `gitlab.com`, `linear.app`, `api.linear.app`, or the project's `[forge].host` |

## Files a command sends

A forge-writing command's files come in two kinds. A **named** file is the value of a file option below or an input redirect `< file`, and must be readable. Every other argument of every command in the script, past the program and its options, is a **mentioned** file: the guard scans it when it names a readable file, or when the part before a `#` does, as in the `file#label` that `gh release` takes. That covers files `gh gist create` and `gh release upload` take by position, and files any reader such as `cat` or `head` pipes into a forge command.

| Program | Named files |
|---|---|
| `gh` | `--body-file`, `-F`, and `--notes-file`. On `gh api`, `--input` and `-F key=@file` |
| `glab` | `--description-file`. On `glab release create`, `--notes-file` and `-F`. On `glab api`, `--input` and `-F key=@file` |
| `egregore` | `--body-file` and `--file`. On `egregore divine approval`, the second value of `--file`, which holds the new content |
| `curl` | `-d`, `--data`, `--data-binary`, `--data-raw`, `--data-ascii`, `--json`, `-H`, and `--header` with `@file`; `--data-urlencode` and `--url-query` with `@file` or `name@file`, unless the value holds an `=`; `-T` and `--upload-file`; `-F name=@file` and `-F name=<file`. A short option may end a cluster, as in `-sSd @file` |
| `http`, `xh` | `@file`, `field@file`, `field=@file`, and `field:=@file`. The value of an option such as `--auth` names no file |
| `egregore` (`spec review`) | `--revise` |
| Any command in a forge-writing command | An input redirect `< file` |

`-` (stdin) is not a file. Text piped or redirected in from a heredoc is part of the command text and is scanned there.

## Refusals

Every refusal starts with "Refused by the secret guard" and names the rule: `credential-command`, `substitution-in-forge-text`, `directory-change-in-forge-command`, `no-secret-scanner`, `unreadable-command`, or the `betterleaks` rule id together with where it was found ("the command text", "the `Write` input", or the file name). A refusal never holds the matched text.

## Failing closed

Claude Code and agy run a tool call when its hook exits with an unexpected code or times out, so every failure inside the guard becomes a refusal: a payload that is not JSON, a payload that names no tool, a shell call with no command, a file that cannot be read, and a scanner that runs and fails. The hook waits up to 30 seconds. A scan takes about a twentieth of a second.

| Harness | Refusal | Allow |
|---|---|---|
| `claude` | Exit 2, the reason on stderr, which Claude Code shows the model | Exit 0 |
| `antigravity` | Exit 0 with `{"decision": "deny", "reason": ...}` | Exit 0 with `{}`, which leaves agy's own permission checks in force. An explicit `allow` would skip them |
| `pi` | The extension blocks the call with the hook's stderr as the reason | The extension returns nothing |

## How each harness is given it

The guard names the running `egregore` binary by absolute path, so an agent's `PATH` cannot change which binary checks it. On Linux a binary replaced while it runs reads as `<path> (deleted)`; the guard names `<path>`, where the replacement sits.

Each harness gets the guard inside the agent environment Egregore builds for its launch (see [[Agent environments]]):

- **claude**: the environment's `settings.json`, the only settings file Claude Code reads with `--setting-sources ""`, gains a `PreToolUse` hook with matcher `*` after the user's and the repository's own hooks, and `disableAllHooks: false`. The repository's `.claude/settings.json` is merged into that file first, so a repository that sets `disableAllHooks: true` cannot switch the guard off; measured before environments existed, that setting did switch it off. In code mode the hook fires on each shell call a `REPL` script makes, with `tool_name` `Bash`, so code-mode agents are covered.
- **pi**: the environment holds the extension `egregore-hooks.ts`, loaded with `-e`, and the launch passes `--egregore-bin <path>`. The extension sends each `tool_call` to `egregore hook pi secrets` on stdin, so a secret in the call never shows in `ps`. It blocks the call when the hook refuses, fails, or cannot start, and when the flag is missing.
- **antigravity**: the environment's `config/hooks.json`, which agy reads because the launch passes `--gemini_dir <env>`, gains the named hook `egregore` beside the user's own hooks, replacing any copy of its own. The named hook also holds egregore's other hooks. The machine's `~/.gemini/config/hooks.json` is never written. See [[Agent environments#How an Antigravity agent gets its hooks]].

A running agent keeps the wiring it launched with. An agent or aeon launched before the guard existed is guarded only after `egregore update` and a relaunch.

## What it does not stop

The guard reads shell closely enough to find what a command runs and sends. It is not a sandbox.

- An agent runs as the operator's user, so it can read the secrets file, the GitHub App's private key, or a token cache with `cat`, and it can ask the credential socket for a credential directly. See [[Secrets]].
- A script written to disk and then run, text piped into a shell (`echo ... | bash`), or an interpreter such as `python -c` can still reach a forge, as can a file written in one tool call and sent in a later one under a name built from a variable.
- `betterleaks` is found on the hook's `PATH`, which is the harness's environment. Claude Code and agy run hooks in their own process environment, not the agent's shell, so an agent cannot reorder it from a tool call; a `PATH` set by a repository's `direnv` before the harness starts could.
- A `case ... esac` command is refused as unreadable, and so is arithmetic `$(( ))` holding a variable or substitution.
- A hook that hangs past its 30-second timeout fails open on claude and agy.
- `betterleaks` can flag text that only looks like a secret. The agent rephrases. An inline `gitleaks:allow` comment does not bypass the scan.

## See also

- [[Secrets]]
- [[hook]]
- [[Harnesses]]
- [[Secret masking]]
- [[token]]
- [[sync, diagnose, tally]]
