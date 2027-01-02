---
summary: Files an issue, opens a pull request after local checks, and merges the default branch inside a sandbox.
tags: [egregore/commands]
---
# file and open

Commands: `egregore issue create`, `egregore pr open`, and `egregore pr merge-default`

`issue create` creates an issue in the configured tracker with a title, a body file, and optional priority, issue type, and extra labels. `--priority` takes a name from the project's [[Labels#Priorities|list of priorities]], or one of Linear's four. It queues the issue for triage only with `--triage`, so follow-ups that coding agents file wait for the maintainer. On GitHub, `--triage` moves the new issue to Todo, where the daemon triages it. On GitLab it adds `egregore:triage`, and on Linear it uses the triage state. Without the flag, a GitHub issue stays in Backlog, and a Linear issue starts in `not_ready_state`, or in a backlog state that no stage uses if the team has no state of that name. `pr open` runs the `preflight` body checks, which require each heading of the project's [[Templates#Pull request template|pull request template]], and, unless `[lint] run` is `ci`, the advisory lints locally, then opens the pull request on the forge. Run from a worktree that carries a [[Fingerprints|fingerprint]], it ends the body with the fingerprint marker, after the checks, so the daemon routes the pull request's CI failures, conflicts, and comments to that worktree's agent.

`pr open` reads the session's [[Agent environments#Model attribution|`model_attribution`]] from `EGREGORE_MODEL_ATTRIBUTION`. While it is on, the body checks accept model attribution, and `pr open` adds the [[triage review#Model attribution marker|model attribution marker]] above the fingerprint marker. While it is off, or in a terminal that Egregore did not launch, `pr open` removes any model attribution marker line from the body.

In a project with the [[Adversarial review]] step, `pr open` asks the daemon for the state of the reviews. It refuses while the change needs a review, a report, or an answer to a finding, and names what is missing. After the body checks, it adds a section with the declined findings and with a review that the operator skipped.

In an [[Archons|archon's]] session, `pr open` first asks the daemon, and refuses a branch that `egregore worktree create` did not make for the archon, or any branch at the `open_pull_requests` limit (see [[Archons#Open a pull request]]). It adds a line to the body that names the archon.

`pr merge-default <commit>` merges that commit of the default branch into the worktree's branch without writing a guarded file. A [[Servitor sandbox|servitor]] or an archon runs it when the daemon hands it a conflict. It works on the current directory unless you pass `--repo-path`. It exits with code 0 when the merge is committed or the branch already holds the commit, and with code 1 when it refuses or stops on conflicts.

## See also

- [[Archons]]
- [[Adversarial review]]
- [[Servitor sandbox#Merging the default branch]]
- [[hook]]
- [[Decision-model lints]]
- [[Labels]]
- [[Templates]]
- [[report]]
