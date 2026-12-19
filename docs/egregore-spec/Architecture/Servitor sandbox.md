# Servitor sandbox

Each servitor runs inside [bubblewrap](https://github.com/containers/bubblewrap) (`bwrap`), so the kernel enforces the guardrails and approvals, not the agent's goodwill or its prompt. The aeon runs outside the sandbox.

## What a servitor sees

`hc run` starts `bwrap` with the servitor's harness inside it. The sandbox has its own PID, IPC, and UTS namespaces, drops every capability, and dies with its terminal. It shares the host's network (see the limits below).

The sandbox mounts these paths:

| Path | Access |
|---|---|
| `/usr`, `/etc`, and the resolver in `/run/systemd/resolve` | Read-only |
| `/tmp`, the home directory, and `$XDG_RUNTIME_DIR` | Empty, so the operator's files, keys, `egregore.db`, and other sockets are hidden |
| The main checkout | Read-only |
| The main checkout's `.git` | Writable for objects, refs, and each worktree's HEAD and index |
| The servitor's worktree and the shared cargo target | Writable |
| Every path `.agents/guardrails` covers in the worktree | Read-only |
| Every file the operator approved for this servitor | Writable |
| The machine's `[sandbox] read_only` paths in the checkout | Read-only, mounted last so no approval reopens them |
| Harness state and sign-in (`~/.claude`, `~/.claude.json`, `~/.pi`, `~/.gemini`, `~/.config/antigravity`, and their caches), `~/.config/egregore/gh`, and the cargo registry | Writable |
| The directory holding `memory.db` (`$ONEIRONAUTICS_DB`, or `~/.agents/insights`) | Writable, so servitors share memory with the daemon and every other session |
| Harness and tool binaries, `~/.rustup`, git config, `~/.ssh/known_hosts` and `~/.ssh/config`, `~/.agents`, the symlink targets inside the harness config, and `$XDG_STATE_HOME/egregore` | Read-only |
| `broker.sock` and the servitor's own board socket | Reachable |

Git reads `.git/config`, hooks, and each worktree's pointers on the host too, and they can name programs to run, such as `core.fsmonitor` or a hook. `[sandbox] read_only` in the [[Machine config]] keeps them read-only in every repository. It defaults to `.git/config`, `.git/hooks/`, each worktree's `commondir`, `gitdir`, and `config.worktree`, and the `.git` pointer files under `.agents/worktrees`. A project's `.agents/guardrails` cannot list them, since it covers only files inside the worktree, where `.git` is a one-line pointer. A servitor cannot run `git config`, and `git push -u` pushes but leaves the upstream unrecorded. The daemon sets `core.hooksPath` before launch, since the `start` hook cannot write it inside the sandbox.

A listed guardrail directory that does not exist yet is created before launch, so the servitor cannot create it either. A granted file that does not exist yet is created empty, since `bwrap` can only mount a path that exists.

## No Herdr

The sandbox unsets `HC_TERMINAL_ID`, `HC_TERMINAL_SOCKET`, and `HC_SCOPE`, and mounts `/dev/null` over the file `hc` resolves to. Through the Herdr socket, `hc exec` and `hc file write` act outside any sandbox, so a servitor has no Herdr at all. Its environment leaves out the Herdr subagent instructions, and the `herdr-context` session hook prints nothing without `HC_TERMINAL_ID`. A servitor reaches the aeon, the operator, and other servitors by `@name` on the [[board]]. The daemon delivers each message from outside.

## Approvals

A servitor that needs a guardrailed file posts a `file_request` with `egregore board post --file <path> <reason>`. Only the operator or the aeon can resolve it. Every launch reads the files approved on threads the servitor started from `egregore.db` and mounts them writable.

When the operator approves a `file_request`, the board relay restarts its author:

1. It stops and removes the servitor's terminal.
2. It starts the harness again in the same worktree and session (`claude --continue`, `pi --continue`, or `agy --conversation <id>` with the latest conversation agy recorded for the worktree).
3. The new session opens with the verdict and a line saying the approved files are writable.

The daemon keeps each servitor's launch spec in memory. A servitor that an earlier daemon launched cannot restart. It hears the verdict and that the files stay read-only, and the daemon logs why.

Review triage still holds every pull request that changes a guardrail path, so an approval lets a servitor write the file, but the operator still signs off on the change.

## Without bubblewrap

The daemon starts without `bwrap` on `PATH`, and its startup shows a `sandbox` line saying that no servitor will start until bubblewrap is installed. Every servitor launch then fails, and each failure shows in the log with the same instruction. No servitor runs outside the sandbox.

## Limits

- The sandbox shares the host's network namespace, so a servitor can reach the X server's abstract socket. Closing it needs a network namespace of its own (issue #470).
- A servitor can move refs in the shared `.git`, including the local default branch. The forge's merge rule and review triage judge what reaches the default branch on the forge.
- A `git checkout` of a branch that changes guardrailed files applies only the files the servitor may write. Review triage holds the result.

## See also

- [[Capabilities and IPC]]
- [[board]]
- [[triage review]]
- [[Agent environments]]
