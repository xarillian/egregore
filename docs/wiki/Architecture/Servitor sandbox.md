# Servitor sandbox

Each servitor runs inside [bubblewrap](https://github.com/containers/bubblewrap) (`bwrap`), so the kernel enforces the guardrails, not the agent's goodwill or its prompt. The aeon runs outside the sandbox.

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
| The machine's `[sandbox] read_only` paths in the checkout | Read-only, mounted last |
| Harness state and sign-in (`~/.claude`, `~/.claude.json`, `~/.pi`, `~/.gemini`, `~/.config/antigravity`, and their caches), `~/.config/egregore/gh`, and the cargo registry | Writable |
| The directory holding `memory.db` (`$ONEIRONAUTICS_DB`, or `~/.agents/insights`) | Writable, so servitors share memory with the daemon and every other session |
| Harness and tool binaries, `~/.rustup`, git config, `~/.ssh/known_hosts` and `~/.ssh/config`, `~/.agents`, the symlink targets inside the harness config, and `$XDG_STATE_HOME/egregore` | Read-only |
| `broker.sock` and the servitor's own board socket | Reachable |

Git reads `.git/config`, hooks, and each worktree's pointers on the host too, and they can name programs to run, such as `core.fsmonitor` or a hook. `[sandbox] read_only` in the [[Machine config]] keeps them read-only in every repository. It defaults to `.git/config`, `.git/hooks/`, each worktree's `commondir`, `gitdir`, and `config.worktree`, and the `.git` pointer files under `.agents/worktrees`. A project's `.agents/guardrails` cannot list them, since it covers only files inside the worktree, where `.git` is a one-line pointer. A servitor cannot run `git config`, and `git push -u` pushes but leaves the upstream unrecorded. The daemon sets `core.hooksPath` before launch, since the `start` hook cannot write it inside the sandbox.

A listed guardrail directory that does not exist yet is created before launch, so the servitor cannot create it either.

## No Herdr

The sandbox unsets `HC_TERMINAL_ID`, `HC_TERMINAL_SOCKET`, and `HC_SCOPE`, and mounts `/dev/null` over the file `hc` resolves to. Through the Herdr socket, `hc exec` and `hc file write` act outside any sandbox, so a servitor has no Herdr at all. Its environment leaves out the Herdr subagent instructions, and the `herdr-context` session hook prints nothing without `HC_TERMINAL_ID`. A servitor reaches the aeon with `egregore divine ask` and the operator with `egregore divine approval` (see [[divine]]). The daemon delivers each answer from outside.

## Issue commands

`egregore.db` stays hidden, so `egregore spec submit` and `egregore issue resolve` go through the servitor's board socket, and the daemon runs them outside the sandbox. The daemon reads the servitor's repository, issue, and worktree from the labels it set on the servitor's terminal, and refuses a command for any other issue. See [[spec submit#From a servitor's sandbox]].

## Approvals

A servitor cannot write a guardrailed file, even after an approval. To change one, it writes the whole new file outside its worktree and runs `egregore divine approval --file <path> <new file> <reason>`, which posts a `file_request`. The request records the file as the servitor saw it and the proposed content, so the operator approves an exact change, which the board shows as a diff. The servitor then ends its turn and gives up its slot.

Only the operator resolves a `file_request`. When the operator approves one, the daemon's approval writer takes these steps:

1. It finds the servitor's worktree in the `egregore.worktree` label that the daemon set on the servitor's terminal. A servitor has no Herdr, so it cannot change the label.
2. It checks that every file still holds what the request recorded, or already holds the approved content. If any file changed in the meantime, it writes none of them.
3. It writes each file in place, so the read-only mount in the running sandbox shows the new content. It opens each path with `openat2` beneath the worktree and refuses any symlink and any path in `.git`, so a servitor cannot redirect the write to the operator's files.
4. It replies on the thread with what it wrote, or why it wrote nothing. The reply reaches the servitor once it has a [[Harness slots|slot]]. A refusal reaches it too, with the operator's note.

An approval writes its content once. A later change, even to the same file, needs a new request. The servitor's terminal stays open throughout, and the [[Stall watch]] leaves it alone while it waits.

Review triage still holds every pull request that changes a guardrail path.

## Without bubblewrap

The daemon starts without `bwrap` on `PATH`, and its startup shows a `sandbox` line saying that no servitor will start until bubblewrap is installed. Every servitor launch then fails, and each failure shows in the log with the same instruction. No servitor runs outside the sandbox.

## Limits

- The sandbox shares the host's network namespace, so a servitor can reach the X server's abstract socket. Closing it needs a network namespace of its own (issue #470).
- A servitor can move refs in the shared `.git`, including the local default branch. The forge's merge rule and review triage judge what reaches the default branch on the forge.
- A `git checkout` of a branch that changes guardrailed files applies only the files the servitor may write. Review triage holds the result.

## See also

- [[Capabilities and IPC]]
- [[divine]]
- [[spec submit]]
- [[resolve]]
- [[triage review]]
- [[Agent environments]]
