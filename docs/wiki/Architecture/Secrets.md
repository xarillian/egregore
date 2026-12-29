---
summary: Where Egregore reads secrets, which identity agents act as on each machine, and how the daemon gives agents credentials without giving them secrets.
tags: [egregore/architecture]
---
# Secrets

Egregore uses these secrets: a GitHub token or a GitHub App key, Linear credentials, a GitLab token, and API keys for [[Jev]] and Resend. A machine sets only the secrets for the features it uses. A missing secret fails only the command or feature that needs it.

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
| `GH_TOKEN`, or its alias `GITHUB_TOKEN` | GitHub, when agents act as the operator |
| `LINEAR_API_KEY` | Linear, when agents act as the operator |
| `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` | Linear, when agents act as the servitor |
| `GITLAB_TOKEN`, or its alias `GL_TOKEN` | GitLab |
| `TYPESAFE_API_KEY` | [[Jev]] |
| `RESEND_API_KEY` | The [[Morning digest]] email |

A line with an unknown name, a repeated name, or an empty value fails with its line number. No error message holds a secret's value.

## Lookup order

Egregore takes each secret from the first of these places that has it:
1. The process environment, under the secret's name or an alias.
2. The secrets file. Inside the daemon, this is the copy the daemon read when it started.
3. The OS keyring entry with service `egregore` and the secret's name as its key. On Linux, Egregore runs `secret-tool lookup service egregore key <NAME>`. On macOS, it runs `security find-generic-password -s egregore -a <NAME> -w`.

For the operator's GitHub token, `gh auth token` comes last.

## Identity

The top-level `identity` key in `~/.config/egregore/config.toml` names who agents act as on this machine. Each machine sets its own value.

| `identity` | GitHub | Linear | GitLab |
|---|---|---|---|
| `"operator"` | The operator's `GH_TOKEN` or `gh` login | `LINEAR_API_KEY` | `GITLAB_TOKEN` |
| `"servitor"` | The GitHub App in `[github_app]`. See [[token]] | The OAuth app from `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` | `GITLAB_TOKEN`, which should hold a project or group bot token |

Without `identity`, a machine with `[github_app]` uses `"servitor"`, and any other machine uses `"operator"`. With `identity = "servitor"`, a GitHub project needs `[github_app]`. See [[Agent terminals and Herdr]] for how each identity reaches an agent's terminal.

## The credential socket

`egregore daemon run` reads the secrets file once, before it connects any project, and keeps the values in memory. A password manager therefore prompts once per daemon start, in the daemon's terminal, and never again for a new agent.

After every project connects, the daemon listens on `$XDG_RUNTIME_DIR/egregore/broker/broker.sock`. Without `XDG_RUNTIME_DIR`, the socket is `~/.cache/egregore/broker/broker.sock`. The socket's directory has mode 700, and the socket has mode 600.

The socket answers for the `identity` and `[github_app]` in force when a client asks, so it follows a machine config that a looping daemon reloads (see [[run#Machine config changes]]). A change to `secrets.env` still needs a restart, because the daemon reads that file once.

A client sends one line and reads one line back. The request is `github`, `linear`, `gitlab`, `ready`, `warnings`, or `build`. The answer is `ok <value>` or `err <reason>`. For `build`, the value is the modification time in Unix seconds and the path of the executable the daemon started from, as they were at startup, such as `1796600000 /home/me/.cargo/bin/egregore`. For `github`, `linear`, and `gitlab`, the value is the credential for the machine's identity: [[token#The token of an agent|an App installation token that cannot post a commit status]] or the operator's token, a Linear `Authorization` header value, or the GitLab token. The daemon never sends `TYPESAFE_API_KEY`, `RESEND_API_KEY`, the Linear client secret, or the App's private key.

`egregore token` and every other Egregore command ask the socket first. When no daemon answers, the command reads the secrets it needs itself. `broker.sock` stays separate from the Cap'n Proto RPC sockets (`divining.sock`, `swarm.sock`, and `factory.sock`) so credential issuance has no Cap'n Proto parser in its code path. See [[Capabilities and IPC]].

## Startup

`egregore` starts the daemon terminal and waits until the socket answers `ready` before it shows the aeon.
- After 3 seconds, `egregore` says to answer any password manager prompt in the daemon's tab.
- If the daemon terminal exits first, `egregore` fails with the last line the daemon printed, and it stops the aeon it started.
- After 300 seconds, `egregore` fails and names the daemon's tab.

An optional secret that is missing never stops the daemon. The daemon prints a warning in its own tab, and `egregore` prints the same warnings before it shows the aeon, in these cases:
- A password manager fails. The warning names the secrets it left unset, and the other secrets still load.
- `[digest]` is enabled and names a recipient, and `RESEND_API_KEY` is not set.
- A project triages with Jev, and `TYPESAFE_API_KEY` is not set.

A credential that a configured project cannot run without, such as the Linear credentials of a Linear project, still stops the daemon.

## Limits

The directory mode is the socket's only access control. Any process that runs as the operator's user can ask the socket for a credential, and it can also read the secrets file and the App's private key. Agents run as the operator's user. The [[Secret guard]] refuses the commands that print a credential, but it does not refuse a file read.

Only an App token can be narrowed. With `identity = "operator"`, and on GitLab and Forgejo under either identity, an agent holds a token that can post a `Review triage` status. The daemon merges only on the verdict it stored (see [[triage review#Where it runs]]), so such a status merges nothing by itself, but a person or a forge rule can take it for a real one.

## See also

- [[token]]
- [[Agent terminals and Herdr]]
- [[Secret guard]]
- [[Forge and tracker contract]]
- [[sync, diagnose, brief, tally]]
