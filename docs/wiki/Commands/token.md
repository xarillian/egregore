---
summary: Prints the GitHub, Linear, or GitLab credential for this machine's agent identity, or answers git as a credential helper.
tags: [egregore/commands]
---
# token

Usage:
- `egregore token [github|linear|gitlab] [--mcp-headers] [--config <path>]`
- `egregore token --git-credential [get|store|erase] [--config <path>]`

`egregore token` prints the credential that agents on this machine act with. The credential belongs to the identity that `identity` names in `~/.config/egregore/config.toml`. See [[Secrets]]. The credential defaults to `github`.

When a daemon is running, `egregore token` asks it over the credential socket, so the command reads no secret itself. Without a daemon, or when the daemon cannot make the credential, the command reads the secrets it needs from the environment, the secrets file, or the keyring. A daemon cannot make a credential whose secret no polled project needed when it started. See [[Secrets#The credential socket]].

| Credential | As the operator | As the servitor |
|---|---|---|
| `github` | `GH_TOKEN`, `GITHUB_TOKEN`, or `gh auth token` | An installation token for the GitHub App in `[github_app]` |
| `linear` | `LINEAR_API_KEY` | `Bearer` and an OAuth app token from `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` |
| `gitlab` | `GITLAB_TOKEN` | `GITLAB_TOKEN` |

The `linear` credential is a complete `Authorization` header value. `--mcp-headers` prints the credential as the JSON object that an MCP client's `headersHelper` reads, such as `{"Authorization": "Bearer ..."}`. For `github` and `gitlab`, the value is `Bearer` and the token.

## GitHub App tokens

The App's settings live in the `[github_app]` table of the machine configuration:

```toml
[github_app]
app_id = 6126230
installation_id = 190686069
private_key_path = "~/.config/egregore/egregore-servitor.2026-12-08.private-key.pem"
```

Egregore signs an RS256 JWT with the private key, which may be a PKCS#1 or a PKCS#8 PEM file. It exchanges the JWT at `POST /app/installations/<installation_id>/access_tokens`. Installation tokens last one hour. Egregore caches the token in memory and in `$XDG_CACHE_HOME/egregore/github-app-token.json` (`~/.cache/egregore/github-app-token.json` when `XDG_CACHE_HOME` is unset), written with mode 600. It reuses the cached token until five minutes before the token expires, then mints a new one. When GitHub answers a call with HTTP 401, Egregore drops the cached token, mints a new one, and retries the call once.

## GitHub App permissions

The App needs these permissions:

| Permission | Level | Used for |
|---|---|---|
| Metadata | read | Every call. GitHub requires it. |
| Contents | write | Pushing branches and merging pull requests |
| Issues | write | Creating, editing, labelling, and commenting on issues, and setting their status |
| Pull requests | write | Opening, updating, commenting on, and merging pull requests |
| Workflows | write | Pushing changes to files under `.github/workflows/` |
| Actions | read | Reading workflow runs and job logs for CI repair |
| Checks | read | Reading the CI results of pull requests in private repositories |
| Commit statuses | write | Reading the `Review triage` and `Lints` statuses, and posting `Review triage` where the daemon judges pull requests |

Without **Checks**, `egregore status` and the daemon report `Resource not accessible by integration (reading ...checkSuites.nodes)`.

A changed permission takes effect only after the installation's owner approves it. After the approval, egregore can keep using a cached token without the permission for up to an hour.

The `app-permissions` check of `egregore diagnose` compares this table with what GitHub granted the installation. See [[sync, diagnose, brief, tally]].

## The token of an agent

Agents get a narrower token than the daemon uses. Egregore reads the App's grant, then asks for a token with the permissions in the table and **Commit statuses** lowered to `read`. It leaves out a permission that the installation lacks. An agent can therefore read the `Review triage` status and cannot post one.

`egregore token github` prints this token, with or without a running daemon. Egregore caches it in `github-app-agent-token.json`, beside the daemon's own token, and never hands out the other one. Each new token of an agent takes two exchanges.

This holds only for the App. Egregore cannot narrow the operator's token. See [[Secrets#Limits]].

## Git credential helper

`egregore token --git-credential` speaks the git credential-helper protocol. On `get` for `host=github.com`, it prints `username=x-access-token` and the GitHub credential as the password. It prints nothing for other hosts, and `store` and `erase` do nothing. Git asks the helper on each push, so an agent that runs longer than an hour still pushes with a fresh token.

## In agent terminals

Agents act as the servitor through wrappers, not through a token in their environment. A servitor terminal finds `gh` and `glab` wrappers first on its `PATH`. Each wrapper runs `egregore token` on every call and passes the token to the real program in its environment. See [[Agent terminals and Herdr]].

Inside an agent that Egregore launched, the [[Secret guard]] refuses `egregore token` unless it is the whole value of a variable assignment that prefixes a command, such as `GH_TOKEN="$(egregore token)" gh pr edit 12 --body-file body.md`. The token then reaches that command's environment and never the agent's view or the text it sends. Git runs `--git-credential` itself, outside the agent's tool calls, so the guard does not see it.

The operator signs off pull requests only in the GitHub web UI or the mobile app. See [[Forge and tracker contract]] for the identity on each tracker.

## See also

- [[Secrets]]
- [[Forge and tracker contract]]
- [[Agent terminals and Herdr]]
- [[Secret guard]]
- [[sync, diagnose, brief, tally]]
