---
summary: The labels on agent terminals, how headings reach each harness, and Herdr tab naming.
tags: [egregore/daemon]
---
# Agent terminals and Herdr

Agent terminals carry `egregore.repo`, `egregore.harness`, `egregore.model`, `egregore.stage`, `egregore.title`, and `egregore.worktree` labels. `egregore.stage` is `spec`, `implement`, `review`, or `repair`. Spec agents, implementing agents, and reviewers also carry `egregore.issue` with the issue they work on. A repair agent carries `egregore.pull_request` with its pull request number instead. On GitLab, where merge requests and issues share numbers, a repair agent on !47 is never taken for the agent of #47. Every agent the daemon launches, apart from a reviewer, carries `egregore.fingerprint`, the [[Fingerprints|fingerprint]] of its work, and the daemon sends work only by that label. The aeon's terminal carries `egregore.role=aeon`, `egregore.model`, and `egregore.aeon-harness`. An [[Archons|archon]]'s terminal carries `egregore.archon` with the archon's full name, `egregore.archon-harness`, `egregore.model`, `egregore.title`, and `egregore.archon-launch`, a hash of what its process was started with. The daemon's own terminal carries `egregore.role=daemon`. No tab holds it, and the [[Desktop window#Daemon page|Daemon page]] of the window shows it. Neither the aeon nor an archon carries `egregore.harness`, which marks a terminal that holds a [[Harness slots|slot]].

Herdr's agent list shows two lines for each agent. The first line is the terminal title, which egregore sets to the agent's heading. The heading of a spec agent, an implementing agent, or a reviewer is its issue key in parentheses and its issue title, such as `(#86) <title>` on GitHub and GitLab or `(VCM-123) <title>` on Linear. A repair agent's heading is `(PR #22) <pull request title>`. Each harness takes the heading differently:
- Claude Code takes it as the session name with `--name`.
- Antigravity takes a `title` command in `--settings` that prints it.
- pi loads an extension with `-e` and takes the heading with `--egregore-heading`. Egregore writes the extension to `$XDG_STATE_HOME/egregore/pi/heading.ts`, or `~/.local/state/egregore/pi/heading.ts` when `XDG_STATE_HOME` is unset.

The second line is the Herdr space and the tab name, such as `egregore - hndvrycm`. When the daemon runs inside a Herdr space, each agent joins that space in a new tab. Its terminal carries `herdr.space` and a `herdr.tab` id that the daemon picks, `tb-egregore-<sigil>-<launch time in milliseconds>`. Once the agent reaches `working`, the daemon names the tab with the agent's servitor sigil, the terminal name, through `egregore-ui do tab.rename`, or `herdr-app` on a machine without the [[Desktop window]]. That command talks only to an open window and never opens one, so a launch never depends on it. When the window is closed, the daemon logs that the tab is not named yet. Every later pass lists the window's tabs with its `ls` command and names each agent tab that still has Herdr's positional name, a name made only of digits. A tab name that someone typed stays as it is. The tab of an archon has the archon's name. A daemon outside a Herdr space adds neither label, and its agents have no tab in Herdr.

## Agent identity

`hc run` does not pass the daemon's environment to the terminal it starts, so Egregore sets the agent identity inside the launched command. It wraps every agent and aeon command in `/bin/sh -c '...; exec "$@"'`. The steps depend on the machine's `identity`. See [[Secrets]].

As the operator, the wrapper unsets every variable that can hold a secret Egregore reads, such as `GH_TOKEN`, `GITHUB_TOKEN`, and `LINEAR_API_KEY`. Agents keep the operator's own logins, such as `gh`'s login and git's credential helper.

As the servitor, Egregore first writes `gh` and `glab` wrappers into `$XDG_STATE_HOME/egregore/bin` (`~/.local/state/egregore/bin` when `XDG_STATE_HOME` is unset). Each wrapper sets `GH_TOKEN` or `GITLAB_TOKEN` from `egregore token` and runs the real program. Egregore rewrites a wrapper only when its content changes, and it removes the wrapper for a program the machine lacks. The terminal's wrapper then runs these steps before it starts the harness:
1. It unsets every variable that can hold a secret.
2. It puts the wrapper directory first on `PATH`.
3. It creates the isolated `GH_CONFIG_DIR`, `$XDG_CONFIG_HOME/egregore/gh` or `~/.config/egregore/gh`, and exports it, so `gh` never reads the operator's login.
4. It points git at `egregore token --git-credential` through `GIT_CONFIG_COUNT` and clears any credential helper set before it.

Under both identities, the wrapper then exports `EGREGORE_MODEL_ATTRIBUTION` as `allowed` or `refused`. While the agent's [[Agent environments#Model attribution|`model_attribution`]] is off, the wrapper also appends the `commit-attribution` git hook to `GIT_CONFIG_COUNT`. The entries go after the servitor's credential helper entries, or after the entries that an operator's terminal already carries.

No token appears in the terminal's environment, `argv`, `ps`, or `hc get --json`. Each `gh` or `glab` call gets a token that the daemon minted for that call, so an agent that runs longer than the token's hour keeps working.

Both sides guard against calling each other in a loop when no token is set:
- Each wrapper checks `EGREGORE_TOOL_WRAPPER` and exits non-zero if already set, then invokes `egregore token` with `EGREGORE_TOOL_WRAPPER=1` and its own wrapper directory removed from `PATH`.
- When `egregore` falls back to `gh auth token`, it skips `gh` if `EGREGORE_TOOL_WRAPPER` is set or `GH_CONFIG_DIR` points to the isolated servitor directory, and otherwise skips the wrapper directory and any file carrying egregore's wrapper header on `PATH`.

`exec` replaces the shell with the harness, so Herdr tracks the harness's status as before. See [[token]].

## See also

- [[Secrets]]
- [[Herdr]]
- [[Harnesses]]
- [[Daemon pass]]
- [[Harness slots]]
- [[status]]
- [[Stall watch]]
