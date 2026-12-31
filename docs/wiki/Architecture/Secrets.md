---
summary: Where Egregore reads secrets, which identity agents act as on each machine, and how the daemon gives agents credentials without giving them secrets.
tags: [egregore/architecture]
---
# Secrets

Egregore uses these secrets: a GitHub token or a GitHub App key, Linear credentials, a GitLab token, a Forgejo token, and an API key for [[Jev]]. A machine sets only the secrets for the features it uses. A missing secret fails only the command, project, or feature that needs it. The operator changes them on the [[#The Keys page]] or by hand.

## The secrets file

`~/.config/egregore/secrets.env` holds one secret per line as `NAME=source`. When `XDG_CONFIG_HOME` is set, the file is `$XDG_CONFIG_HOME/egregore/secrets.env`. Egregore refuses the file when any user other than its owner can read it, and the error names the `chmod 600` command that fixes it.

```sh
GH_TOKEN=ghp_example
LINEAR_API_KEY=op://Private/Linear/credential
TYPESAFE_API_KEY=bw://typesafe
```

Egregore skips blank lines and lines that start with `#`. A line may start with `export`, and a value may sit inside one pair of single or double quotes. Each source is one of these:
- A literal value.
- A 1Password reference that starts with `op://`. Egregore reads every 1Password reference in one `op inject` run.
- A Bitwarden item, written `bw://<item>`. Egregore reads the item's password with `bw get password <item>`. When `BW_SESSION` is set, Egregore uses that session. Otherwise it runs `bw unlock --raw` once, reads every item, and runs `bw lock` afterwards.

The file accepts these names:

| Name | Read by |
|---|---|
| `GH_TOKEN`, or its alias `GITHUB_TOKEN` | GitHub, when agents act as the operator. When they act as the servitor, only the daemon reads it, to [[Pull request control\|approve pull requests]] in the operator's name |
| `LINEAR_API_KEY` | Linear, when agents act as the operator |
| `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` | Linear, when agents act as the servitor |
| `GITLAB_TOKEN`, or its alias `GL_TOKEN` | GitLab |
| `FORGEJO_TOKEN` | Forgejo |
| `GITLAB_OPERATOR_TOKEN` and `FORGEJO_OPERATOR_TOKEN` | The daemon, to [[Pull request control\|approve pull requests]] in the operator's name. The token is the operator's own, and agents never get it |
| `TYPESAFE_API_KEY` | [[Jev]] |

A line with an unknown name, a repeated name, or an empty value fails with its line number. No error message holds a secret's value.

## Lookup order

Egregore takes each secret from the first of these places that has it:
1. The process environment, under the secret's name or an alias.
2. The secrets file. Inside the daemon, this is what the daemon last read. A password manager entry that the daemon has not read falls through to the keyring.
3. The OS keyring entry with service `egregore` and the secret's name as its key. On Linux, Egregore runs `secret-tool lookup service egregore key <NAME>`. On macOS, it runs `security find-generic-password -s egregore -a <NAME> -w`.

For the operator's GitHub token, `gh auth token` comes last.

## What the daemon reads

`egregore daemon run` loads the manifests of the projects it polls, reads the secrets file, and then connects the projects. It holds every literal value in the file. It reads a 1Password or Bitwarden entry only when the environment does not set the secret and one of these needs it:

| What needs the secret | Secret | Without the secret |
|---|---|---|
| A project on GitHub, when agents act as the operator | `GH_TOKEN` | Egregore uses the `gh` login, and the project waits if there is none |
| A project on GitLab | `GITLAB_TOKEN` | The project waits |
| A project on Forgejo | `FORGEJO_TOKEN` | The project waits |
| A project on GitHub, when agents act as the servitor | `GH_TOKEN` | You cannot approve its pull requests in the window unless `gh` is logged in |
| A project on GitLab or Forgejo | `GITLAB_OPERATOR_TOKEN` or `FORGEJO_OPERATOR_TOKEN` | You cannot approve its pull requests in the window |
| A project that tracks issues in Linear | The identity's Linear secrets | The project waits |
| `[snags]` that names a GitHub repository, when agents act as the operator | `GH_TOKEN` | The project's snags are not filed unless `gh` is logged in |
| `[snags]` that names a Linear team | The identity's Linear secrets | The project's snags are not filed |
| A project that triages with Jev in the daemon, which is so when the daemon triages its issues in the queue or [[triage review#Where it runs\|judges its pull requests]] | `TYPESAFE_API_KEY` | The project's triage fails |

A project that waits is left out of every pass, and the daemon runs for the others. This also holds with `--once`. The daemon warns `Agents cannot work on <repo>: <reason>`, and connects the project when the key arrives.

A daemon in a terminal of the [[Desktop window]] has the window ask for a password manager that is locked. See [[#Unlocking in the window]]. Any other daemon asks in its terminal. Before a password manager starts, it names what needs the password manager and asks whether to unlock it:

```
Bitwarden holds secrets that egregore needs now:
  FORGEJO_TOKEN: acme/widgets is on Forgejo. Without it, agents cannot work on it.
Type y and press Enter to unlock Bitwarden, or press Enter to skip it:
```

- **`y`:** the password manager starts and asks for its own password or approval. Egregore never reads a password that you type in the terminal.
- **Enter alone, any other answer, or end of input:** the password manager never starts, and its secrets stay unset.
- **Ctrl-C:** Egregore stops.

Egregore asks nothing for Bitwarden when `BW_SESSION` is set, or for 1Password when `OP_SERVICE_ACCOUNT_TOKEN` or `OP_CONNECT_TOKEN` is set. When stdin or stderr is not a terminal, Egregore starts no password manager that it has to ask about, and it warns about each secret left unset. For such a daemon, set the values in the environment or as literals in `secrets.env`.

The daemon never asks again by itself. When a config or manifest edit needs a secret that a password manager still holds, the project waits, and the warning says to unlock the password manager in **Config**, under **Keys**, or to restart Egregore. The daemon finds what needs a secret in the manifest of each checkout, while review triage uses the manifest on the default branch. A checkout that is behind its default branch can therefore leave `TYPESAFE_API_KEY` unread. The error then names the checkout. Update it. The daemon reads the manifest again before its next pass.

Egregore cannot see every use of a credential. For example, a role's MCP server can call `egregore token linear` in a project that needs no Linear secret. If only a password manager keeps that secret, the daemon does not read it, and the agent gets no credential. Set the value in the environment or as a literal in `secrets.env`.

A looping daemon reads `secrets.env` again before each pass, and at once after a change in the window. When a key changed, it connects every project again with the new keys and logs `Reloaded the keys.` A file that it cannot read, or keys that do not work, leave the earlier keys in force. A key that changed in the keyring outside Egregore, or a changed `gh` login, reaches a waiting project before the next pass, and a connected project after a restart.

## The Keys page

**Config > Global > Keys** in the [[Desktop window]] lists each key that the machine's identity can use. A row shows where the key is kept, which projects need it, and a red mark when it is missing or locked. The page never shows a value.

- **A key** that you paste goes to the OS keyring. A reference that starts with `op://` or `bw://` goes to `secrets.env`. Saving to one place removes the key from the other, because `secrets.env` would hide the keyring.
- **An earlier source** that hides a stored key is named in the row, such as `GH_TOKEN in the environment overrides this key.` The page changes neither the environment nor the `gh` login.
- **A key that stands in** for a password manager reference that was not read is named too, such as `egregore has not read bw://github, so it uses this key.` The row has no red mark, and **Unlock** reads the reference.
- **The same reference** saved again makes Egregore read the entry again, which picks up a key that changed in the password manager.
- **A keyring that asks** to be unlocked and gets no answer within 2 seconds does not hold up the page. The page shows the rows of the last lookup, and Egregore looks in the keyring for the page again after 5 minutes, or after a key changes.
- **Undo** puts back both places for `undo_secs` ([[Machine config]]). It refuses when `secrets.env` changed in the meantime. A reference that the daemon had read counts as read again, so nothing has to be unlocked twice.
- **The App's rows** appear with `identity = "servitor"`: the App ID, the installation ID, and the path of the private key file. They are settings of `[github_app]`, so they are saved with the other changes of the Config page.

The daemon makes every change and starts every password manager. The window reads and changes the keys through `keys.sock` ([[Capabilities and IPC]]), so the page needs a running daemon.

### Unlocking in the window

When a daemon in the window needs a locked password manager at startup, a request covers the window until you unlock it or skip it. It names each key, what needs it, and what stops without it. After you skip it, the key stays marked on the Keys page, where **Unlock** opens the request again. Saving a reference that a project needs opens it too.

The request has the keyboard for as long as it is open, and it stays open with what you typed while the daemon refuses or does not answer a read. It closes when nothing needs the password manager any more, when you skip it, or when the daemon stops. If you skip the request of a start while the daemon answers no read, it closes at once, and it opens again if the start still waits when the daemon answers.

- **Bitwarden:** you type the master password. Egregore passes it to `bw unlock --raw` on standard input, and never puts it in an argument, a file, or a log. The daemon keeps neither the password nor the Bitwarden session.
- **1Password:** it asks for its own approval, and Egregore gets no password.

A password manager gets 60 seconds for each command that Egregore starts without a terminal. Egregore then stops the command and says so in the request.

### What the window protects

The rows, the box for a key, and the request are native parts of the window. What you type there stays out of the mod runtime, out of the shared state, and out of every log.

This is no protection against a mod. A mod is trusted code that runs as you. It can read `secrets.env` and the keyring, and it can draw a request of its own that looks like this one. Install only mods that you have read.

## Identity

The top-level `identity` key in `~/.config/egregore/config.toml` names who agents act as on this machine. Each machine sets its own value.

| `identity` | GitHub | Linear | GitLab |
|---|---|---|---|
| `"operator"` | The operator's `GH_TOKEN` or `gh` login | `LINEAR_API_KEY` | `GITLAB_TOKEN` |
| `"servitor"` | The GitHub App in `[github_app]`. See [[token]] | The OAuth app from `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` | `GITLAB_TOKEN`, which should hold a project or group bot token |

Without `identity`, a machine with `[github_app]` uses `"servitor"`, and any other machine uses `"operator"`. With `identity = "servitor"`, a GitHub project needs `[github_app]`. See [[Agent terminals and Herdr]] for how each identity reaches an agent's terminal.

## The credential socket

The daemon keeps the secrets it read in memory (see [[#What the daemon reads]]). A password manager therefore prompts at most once as the daemon starts, and never again for a new agent. It asks again when the operator unlocks it or saves a reference on the Keys page.

Once every project is connected or waits for a key, the daemon listens on `$XDG_RUNTIME_DIR/egregore/broker/broker.sock`. Without `XDG_RUNTIME_DIR`, the socket is `~/.cache/egregore/broker/broker.sock`. The socket's directory has mode 700, and the socket has mode 600.

The socket answers for the `identity` and `[github_app]` in force when a client asks, so it follows a machine config that a looping daemon reloads (see [[run#Machine config changes]]). It follows a changed key in the same way.

A client sends one line and reads one line back. The request is `github`, `linear`, `gitlab`, `ready`, `warnings`, or `build`. The answer is `ok <value>` or `err <reason>`. For `build`, the value is the modification time in Unix seconds and the path of the executable the daemon started from, as they were at startup, such as `1796600000 /home/me/.cargo/bin/egregore`. For `github`, `linear`, and `gitlab`, the value is the credential for the machine's identity: [[token#The token of an agent|an App installation token that cannot post a commit status]] or the operator's token, a Linear `Authorization` header value, or the GitLab token. The daemon never sends `TYPESAFE_API_KEY`, the Linear client secret, or the App's private key.

`egregore token` and every other Egregore command ask the socket first. When no daemon answers, or the daemon cannot make the credential, the command reads the secrets it needs itself. This lets a command in a project that the daemon does not poll use a secret that the daemon did not read. The command asks nothing before a password manager starts, and it looks each secret up at most once. When neither gives a credential, the error holds both reasons. For a credential that depends on `identity`, a command that finds no readable machine config returns the daemon's error instead of guessing the identity. A sandboxed agent cannot read the secrets file, so it gets the error. `broker.sock` stays separate from the Cap'n Proto RPC sockets (`divining.sock`, `swarm.sock`, `factory.sock`, and `keys.sock`) so credential issuance has no Cap'n Proto parser in its code path. See [[Capabilities and IPC]].

## Startup

`egregore` starts the daemon terminal and waits until the socket answers `ready` before it shows the aeon.
- After 3 seconds, `egregore` says to answer any password manager prompt in the daemon's tab.
- If the daemon terminal exits first, `egregore` fails with the last line the daemon printed, and it stops the aeon it started.
- After 300 seconds, `egregore` fails and names the daemon's tab.

A secret that is missing never stops the daemon. The daemon prints a warning in its own tab, and `egregore` prints the same warnings before it shows the aeon, in these cases:
- A password manager fails or does not have one of the entries, or there is no terminal to ask on. The warning names the secrets left unset, and the other secrets still load. A password manager that the operator skips gives no warning of its own.
- A project's `[snags]` names a Linear team, and the identity's Linear secrets are not set.
- A project triages with Jev in the daemon, and `TYPESAFE_API_KEY` is not set.
- A project waits for a key that it cannot run without, also when the operator skipped its password manager.

A secrets file that cannot be read, or an App key that does not load, still stops the daemon.

## Limits

The directory mode is the socket's only access control. Any process that runs as the operator's user can ask the socket for a credential, and it can also read the secrets file and the App's private key. Such a process can also change a key or start an unlock through `keys.sock`, but no answer on that socket holds a value. Agents run as the operator's user. The [[Secret guard]] refuses the commands that print a credential, but it does not refuse a file read.

Only an App token can be narrowed. With `identity = "operator"`, and on GitLab and Forgejo under either identity, an agent holds a token that can post a `Review triage` status. The daemon merges only on the verdict it stored (see [[triage review#Where it runs]]), so such a status merges nothing by itself, but a person or a forge rule can take it for a real one.

## See also

- [[token]]
- [[Agent terminals and Herdr]]
- [[Secret guard]]
- [[Forge and tracker contract]]
- [[sync, diagnose, tally]]
