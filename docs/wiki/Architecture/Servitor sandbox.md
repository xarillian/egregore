# Servitor sandbox

Each servitor runs inside [bubblewrap](https://github.com/containers/bubblewrap) (`bwrap`), so the kernel enforces the guardrails, not the agent's goodwill or its prompt. The aeon runs outside the sandbox.

## What a servitor sees

`hc run` starts `bwrap` with the servitor's harness inside it. The sandbox has its own PID, IPC, and UTS namespaces, drops every capability, and dies with its terminal. It shares the host's network (see the limits below).

The sandbox mounts these paths:

| Path | Access |
|---|---|
| `/usr`, `/etc`, and the resolver in `/run/systemd/resolve` | Read-only |
| `/tmp`, the home directory, and `$XDG_RUNTIME_DIR` | Empty, so the operator's files, keys, `egregore.db`, and other sockets are hidden, `keys.sock` included |
| The main checkout | Read-only |
| The main checkout's `.git` | Writable for objects, refs, and each worktree's HEAD and index |
| The servitor's worktree and the [[Usage optimization#Shared build cache\|shared build cache]] | Writable |
| Each directory between the worktree and a guarded path | Writable, and mounted onto itself so that the servitor cannot move it aside |
| Every path `.agents/guardrails` covers in the worktree | Read-only |
| The machine's `[sandbox] read_only` paths in the checkout | Read-only, mounted last |
| Harness state and sign-in (`~/.claude`, `~/.claude.json`, `~/.pi`, `~/.gemini`, `~/.config/antigravity`, and their caches), `~/.config/egregore/gh`, and the cargo registry | Writable |
| The directory holding `memory.db` (`$ONEIRONAUTICS_DB`, or `~/.local/state/oneironautics`) | Writable, so servitors share memory with the daemon and every other session |
| Harness and tool binaries, `~/.rustup`, git config, `~/.ssh/known_hosts` and `~/.ssh/config`, the symlink targets inside the harness config, `~/.config/egregore/templates` with its symlink targets (see [[Templates#Sandbox]]), and `$XDG_STATE_HOME/egregore/{environments,pi}` | Read-only |
| The directory of `broker.sock`, and the directory of the servitor's own board socket | Read-only, and the sockets in them are reachable. A socket that a restarted daemon binds there appears in the running sandbox |

Git reads `.git/config`, hooks, and each worktree's pointers on the host too, and they can name programs to run, such as `core.fsmonitor` or a hook. `[sandbox] read_only` in the [[Machine config]] keeps them read-only in every repository. It defaults to `.git/config`, `.git/hooks/`, each worktree's `commondir`, `gitdir`, and `config.worktree`, and the `.git` pointer files under `.agents/worktrees`. A project's `.agents/guardrails` cannot list them, since it covers only files inside the worktree, where `.git` is a one-line pointer. A servitor cannot run `git config`, and `git push -u` pushes but leaves the upstream unrecorded. The daemon sets `core.hooksPath` before launch, since the `start` hook cannot write it inside the sandbox.

`$XDG_STATE_HOME/egregore/environments/manifest_defaults.toml` is a machine config that holds the `[defaults]` tables and nothing else. The daemon writes the file at start and after each reload, and each sandbox sets `EGREGORE_MANIFEST_DEFAULTS` to its path, so `egregore` inside the sandbox reads a manifest as the daemon does. The mount is read-only.

A listed guardrail directory that does not exist yet is created before launch, so the servitor cannot create it either.

## The sandbox of a reviewer

The reviewer of the [[Adversarial review]] step reads code that another agent wrote and must not change it. The daemon makes a copy of the reviewed commit and its history below `$XDG_STATE_HOME/egregore/reviews/`, outside every sandbox, and the reviewer runs in the copy. Its mounts differ from those of a servitor:

| Path | Reviewer |
|---|---|
| Its working directory | The copy, read-only, `.git` included |
| The implementing agent's worktree, the main checkout, and its `.git` | Not mounted |
| The shared build cache and the cargo registry | Not mounted |
| The directory of `broker.sock`, and `~/.config/egregore/gh` | Not mounted, so it has no credential for the forge |
| `~/.gitconfig`, `~/.config/git`, and `~/.ssh` | Not mounted |
| `/tmp`, `/dev/shm`, `$XDG_RUNTIME_DIR`, and the home directory around the mounts | Empty and writable, at most 256 MiB each |
| Harness state and sign-in, and the directory of `memory.db` | Writable, as for a servitor |

- The copy keeps the URL of `origin` without its sign-in, because `egregore` reads the repository's name from it.
- A reviewer does not build. `/tmp` is in memory that all agents share, so a build there fails with "No space left on device" once it passes the limit.

## No Herdr

The sandbox unsets `HC_TERMINAL_ID`, `HC_TERMINAL_SOCKET`, and `HC_SCOPE`, and mounts `/dev/null` over the file `hc` resolves to. Through the Herdr socket, `hc exec` and `hc file write` act outside any sandbox, so a servitor has no Herdr at all. Its environment leaves out the Herdr subagent instructions, and the `herdr-context` session hook prints nothing without `HC_TERMINAL_ID`. A servitor reaches the aeon with `egregore divine ask` and the operator with `egregore divine approval` (see [[divine]]). The daemon delivers each answer from outside.

## Issue commands

`egregore.db` stays hidden, so `egregore spec submit` and `egregore issue resolve` go through the servitor's board socket, and the daemon runs them outside the sandbox. The daemon reads the servitor's repository, issue, and worktree from the labels it set on the servitor's terminal, and refuses a command for any other issue. See [[spec submit#From a servitor's sandbox]] and [[review]].

`egregore snag` goes through the same socket. A servitor can report a snag about any project that the machine config lists. See [[report#From an agent's socket]].

## Approvals

A servitor cannot write a guardrailed file, even after an approval. To change one, it writes the whole new file outside its worktree and runs `egregore divine approval --file <path> <new file> <reason>`, which posts a `file_request`. The request records the file as the servitor saw it and the proposed content, so the operator approves an exact change, which the board shows as a diff. The servitor then ends its turn and gives up its slot.

Only the operator resolves a `file_request`. When the operator approves one, the daemon's approval writer takes these steps:

1. It finds the servitor's worktree in the `egregore.worktree` label that the daemon set on the servitor's terminal. A servitor has no Herdr, so it cannot change the label.
2. It checks that every file still holds what the request recorded, or already holds the approved content. If any file changed in the meantime, it writes none of them.
3. It writes each file in place, so the read-only mount in the running sandbox shows the new content. It opens each path beneath the worktree (with `openat2` on Linux, and one component at a time with `openat` and `O_NOFOLLOW` elsewhere) and refuses any symlink and any path in `.git`, so a servitor cannot redirect the write to the operator's files.
4. It replies on the thread with what it wrote, or why it wrote nothing. The reply reaches the servitor once it has a [[Harness slots|slot]]. A refusal reaches it too, with the operator's note.

An approval writes its content once. A later change, even to the same file, needs a new request. The servitor's terminal stays open throughout, and the [[Stall watch]] leaves it alone while it waits.

Review triage still holds every pull request that changes a guardrail path.

## Merging the default branch

Git cannot replace a file that is mounted read-only, so a plain `git merge` fails when the default branch changed a guarded file. The daemon and the servitor split the merge between them, and neither step needs an approval for content that the default branch already holds.

A guarded file is one that `.agents/guardrails` covers, either in the worktree or at the commit being merged. The files of an earlier merge that stopped or was aborted stay committed on the branch, and they still count as the default branch's content, not as the servitor's change.

### The daemon brings the files

Before the daemon sends a conflict message or launches a conflict repair agent, it writes into the worktree the version of each guarded file at the default branch tip. It takes a file only when the default branch changed it and the servitor's branch did not. The daemon log names each file.

- **Where the content comes from:** the daemon reads the tip SHA from the forge. It copies that one commit into a new bare repository under `$XDG_STATE_HOME/egregore`, which servitors cannot write, and reads the content only from that copy. A fetch recomputes every object hash, so an object that a servitor planted in the shared `.git` fails the fetch. A servitor that moves `origin/main` changes nothing.
- **How the content is written:** the daemon uses the writer that [[#Approvals|approvals]] use. It writes each file in place, so the read-only mount shows the new content. It deletes a removed file and keeps the directory. The daemon never runs `git merge` or `git checkout` in a worktree.
- **When the servitor is replaced:** a running sandbox cannot gain a mount. If the merge adds a guarded path that the sandbox does not mount, such as a new file that `.agents/guardrails` lists by name, the daemon writes nothing and closes the terminal. The next pass launches a new agent in the same worktree, and its sandbox has the mount. The closed agent does not use up a hand-over attempt.

The daemon writes nothing while a merge is under way, or when the branch already holds the tip.

### The servitor merges

The servitor runs `egregore pr merge-default <tip>`, as the conflict message tells it to. The command takes these steps:

1. It refuses to start if the daemon has not brought every guarded file at that commit, or if another tracked file has uncommitted changes.
2. It commits the files that the daemon brought, in a `chore: take guarded files from` commit. Hooks do not run for this commit, because it holds only default branch content.
3. It runs `git merge` on the commit. Both sides now agree on the guarded files that were brought, so git does not touch them.

If git fails partway, the command resets the worktree and removes the files that the merge created.

### A guarded file that both sides changed

The content of such a file still needs an approval. The command gives the file a merge driver that always fails, so git reports a conflict and leaves the file as it was. The servitor writes the whole merged file outside the worktree, requests an [[#Approvals|approval]], and runs `git add <path>` after the daemon writes it. To abort instead, it runs `git add <path>` and then `git merge --abort`.

## The archon sandbox

Every configured archon runs in one sandbox, which `crates/swarm/runtime/src/sandbox/persistent.rs` builds. It has no setting that turns it off or picks another one. The aeon runs outside it.

The sandbox starts with `--clearenv`, and passes on an explicit list of variables. It has no `--new-session`, because the harness would then not hear that its terminal changed size. A program in the sandbox can therefore type into the archon's terminal where the kernel allows the `TIOCSTI` call. Linux 6.2 and later refuse it when `sysctl dev.tty.legacy_tiocsti` is 0. Its tools act as the same identity as a servitor's (see [[Secrets]]). With `network = "none"`, it has no network.

Later mounts cover earlier ones. The order is:

1. The system directories read-only, and an empty `/tmp` and `$XDG_RUNTIME_DIR`.
2. `archons/<name>/home` as the home directory, writable. The sandbox creates `.gemini/antigravity-cli` and `.gemini/config/projects` in it, because an environment for Antigravity links to them and `agy` does not start when these links lead nowhere.
3. `$XDG_STATE_HOME/egregore/{environments,pi,bin}` read-only. `bin` holds the `gh` and `glab` that ask the daemon for a token.
4. `archons/<name>/workspace`, where the archon starts, and `archons/<name>/sessions`, both writable. Their parent stays unmounted, so the archon cannot put a link in the place of its home. An archon does not start while one of its folders is a symbolic link. The folders of other archons stay hidden.
5. Harness sign-in and tools from the operator's home read-only, and the directory of `memory.db` writable.
6. The directories of `broker.sock` and of the archon's own sockets read-only.
7. The machine's [[Templates#Sandbox|templates]] and the paths in `read_only_paths` read-only.
8. For each project in `implement_in`: its checkout read-only, its `.git` writable, and the machine's `[sandbox] read_only` paths in it read-only.
9. `archons/<name>/worktrees` read-only, so a worktree made after the launch cannot be written.
10. Each worktree that the ledger records for the archon, writable.
11. Each directory between such a worktree and a guarded path, writable and mounted onto itself, so that the archon cannot move it aside.
12. Every path that `.agents/guardrails` covers in the worktree, and the worktree's `.git` file, read-only.

For an archon that a project defines, `read_only_paths` is the project's checkout or paths inside it, unless the machine config approves others. No mount shows it another project's checkout. It has every other mount and socket of this list, which includes `memory.db` and the harness sign-in. See [[Archons#What a project's archon may reach]].

A project that leaves `implement_in` loses its mounts at the archon's next launch. [[Archons]] describes how an archon gets a worktree.

An archon requests an [[#Approvals|approval]] as a servitor does, from inside the worktree. An archon can have several worktrees and its terminal has no label for them, so the request carries the worktree's [[Fingerprints|fingerprint]]. The approval writer writes only into a worktree that the ledger records for that archon with that fingerprint. Otherwise it writes nothing and says so on the thread.

## Scopes and limits

On a host with a systemd user session, `systemd-run` starts each servitor, archon, and aeon in a scope of its own in `egregore-agents.slice`. The scope is outside `bwrap`, which hides the session bus. See [[Usage optimization#CPU and memory limits]].

## Without bubblewrap

The daemon starts without `bwrap` on `PATH`, and its startup shows a `sandbox` line saying that no servitor will start until bubblewrap is installed. Every servitor launch then fails, and each failure shows in the log with the same instruction. No servitor runs outside the sandbox.

## Limits

- The sandbox shares the host's network namespace, so a servitor can reach the X server's abstract socket. Closing it needs a network namespace of its own (issue #470).
- A servitor can move refs in the shared `.git`, including the local default branch. The forge's merge rule and review triage judge what reaches the default branch on the forge.
- An archon can move refs in the `.git` of each project in `implement_in` too, and add worktrees there by hand.
- A `git checkout` of a branch that changes guardrailed files applies only the files the servitor may write. Review triage holds the result.
- When the default branch removes a guarded file that `.agents/guardrails` lists by name, a servitor can create a new file at that path, because no mount can cover a file that does not exist. A file removed from a guarded directory stays locked. Review triage holds a pull request that adds the file back.
- When `.gitattributes` gives a guarded file its own `merge` attribute and both sides changed the file, that attribute wins over the failing driver. `egregore pr merge-default` refuses to start, and the operator has to help.
- The daemon does not read a file over 16 MiB at a guarded path, and treats it as a change that needs an approval.
- `git mv` cannot move a file into or out of a directory that has its own mount, and fails with `Invalid cross-device link`. Plain `mv` works.
- A `git pull` of a branch that the merge queue updated on the forge still fails when the update changed a guarded file.
- If something kills `egregore pr merge-default` while git writes files, the files that git had written stay in the worktree.

## See also

- [[Archons]]
- [[Capabilities and IPC]]
- [[divine]]
- [[file and open]]
- [[Merge queue]]
- [[spec submit]]
- [[resolve]]
- [[triage review]]
- [[Agent environments]]
