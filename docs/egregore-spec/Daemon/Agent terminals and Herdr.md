---
summary: The labels on agent terminals, how headings reach each harness, and Herdr tab naming.
tags: [egregore/daemon]
---
# Agent terminals and Herdr

Agent terminals carry `egregore.repo`, `egregore.harness`, `egregore.model`, and `egregore.stage` labels. `egregore.stage` is `spec`, `implement`, or `repair`. Spec and implementing agents also carry `egregore.issue` with the issue they work on. A repair agent carries `egregore.pull_request` with its pull request number instead. On GitLab, where merge requests and issues share numbers, a repair agent on !47 is never taken for the agent of #47. Every agent the daemon launches carries `egregore.fingerprint`, the [[Fingerprints|fingerprint]] of its work, and the daemon sends work only by that label.

Herdr's agent list shows two lines for each agent. The first line is the terminal title, which egregore sets to the agent's heading. A spec or implementing agent's heading is its issue key in parentheses and its issue title, such as `(#86) <title>` on GitHub and GitLab or `(VCM-123) <title>` on Linear. A repair agent's heading is `(PR #22) <pull request title>`. Each harness takes the heading differently:
- Claude Code takes it as the session name with `--name`.
- Antigravity takes a `title` command in `--settings` that prints it.
- pi loads an extension with `-e` and takes the heading with `--egregore-heading`. Egregore writes the extension to `$XDG_STATE_HOME/egregore/pi/heading.ts`, or `~/.local/state/egregore/pi/heading.ts` when `XDG_STATE_HOME` is unset.

The second line is the Herdr space and the tab name, such as `egregore - hndvrycm`. When the daemon runs inside a Herdr space, each agent joins that space in a new tab. Its terminal carries `herdr.space` and a `herdr.tab` id that the daemon picks, `tb-egregore-<sigil>-<launch time in milliseconds>`. Once the agent reaches `working`, the daemon names the tab with the agent's servitor sigil, the terminal name, through `herdr-app do tab.rename`. `herdr-app` talks only to an open Herdr window and never opens one, so a launch never depends on the app. When the app is closed, the daemon logs that the tab is not named yet. Every later pass lists the app's tabs with `herdr-app ls` and names each agent tab that still has Herdr's positional name, a name made only of digits. A tab name that someone typed stays as it is. A daemon outside a Herdr space adds neither label, and its agents do not appear in Herdr.

## Agent identity

`hc run` does not pass the daemon's environment to the terminal it starts, so egregore sets the agent identity inside the launched command. When `[github_app]` is set, egregore wraps every agent and demiurge command in `/bin/sh -c '...; exec "$@"'`. The wrapper runs these steps before it starts the harness:
- It creates the isolated `GH_CONFIG_DIR`, `$XDG_CONFIG_HOME/egregore/gh` or `~/.config/egregore/gh`, and exports it.
- It unsets `GITHUB_TOKEN`.
- It sets `GH_TOKEN` from `egregore token`, so the token never appears in `argv`, `ps`, or `hc get --json`.
- It points git at `egregore token --git-credential` through `GIT_CONFIG_COUNT` and clears any credential helper set before it.
- It unsets `LINEAR_API_KEY` when `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` are set.

`exec` replaces the shell with the harness, so Herdr tracks the harness's status as before. See [[token]].

## See also

- [[Herdr]]
- [[Harnesses]]
- [[Daemon pass]]
- [[Harness slots]]
- [[status]]
- [[Stall watch]]
