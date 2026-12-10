---
summary: Prints a GitHub App installation token for the agent identity, or answers git as a credential helper.
tags: [egregore/commands]
---
# token

Usage: `egregore token [--config <path>]` and `egregore token --git-credential [get|store|erase] [--config <path>]`

Agents write to GitHub as the `egregore-servitor` GitHub App, not as the maintainer. The App's settings live in the `[github_app]` table of the machine configuration, `~/.config/egregore/config.toml`:

```toml
[github_app]
app_id = 6126230
installation_id = 190686069
private_key_path = "~/.config/egregore/egregore-servitor.2026-12-08.private-key.pem"
```

`egregore token` prints an installation token for the App. It signs an RS256 JWT with the private key, which may be a PKCS#1 or a PKCS#8 PEM file, and exchanges the JWT at `POST /app/installations/<installation_id>/access_tokens`. Installation tokens last one hour. Egregore caches the token in memory and in `$XDG_CACHE_HOME/egregore/github-app-token.json` (`~/.cache/egregore/github-app-token.json` when `XDG_CACHE_HOME` is unset), written with mode 600. It reuses the cached token until five minutes before the token expires, then mints a new one. When GitHub answers a call with HTTP 401, egregore drops the cached token, mints a new one, and retries the call once.

`egregore token --git-credential` speaks the git credential-helper protocol. On `get` for `host=github.com`, it prints `username=x-access-token` and the installation token as the password. It prints nothing for other hosts, and `store` and `erase` do nothing. An agent that runs longer than an hour can still push, because git asks the helper for a fresh token on each push.

Inside an agent Egregore launched, the [[Secret guard]] refuses `egregore token` unless it is the whole value of a variable assignment prefixing a command, such as `GH_TOKEN="$(egregore token)" gh pr edit 12 --body-file body.md`. The token then reaches that command's environment and never the agent's view or text it sends. Git runs `--git-credential` itself, outside the agent's tool calls, so the guard does not see it.

## Interactive sessions

An interactive agent session moves onto the App identity the same way a launched agent does. The maintainer installs a `gh` wrapper that sets three things before it runs the real `gh`:
- `GH_CONFIG_DIR=~/.config/egregore/gh`, an empty directory, so `gh` never reads the maintainer's `~/.config/gh` or the OS keyring. Without `GH_TOKEN`, `gh` then fails instead of falling back to the maintainer's login.
- `GH_TOKEN=$(egregore token)`.
- The git credential helper `!egregore token --git-credential`.

The maintainer signs off pull requests only in the GitHub web UI or the mobile app. See [[Forge and tracker contract]] for the identity on each tracker.

## See also

- [[Forge and tracker contract]]
- [[Agent terminals and Herdr]]
- [[Secret guard]]
- [[sync, diagnose, brief, tally]]
