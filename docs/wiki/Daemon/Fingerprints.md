---
summary: The fingerprint that ties an issue's agents, worktree, and pull request together, and how the daemon routes work by it.
tags: [egregore/daemon]
---
# Fingerprints

A fingerprint names one piece of factory work: an issue with its agents, worktree, and pull request. The daemon sends work only to an agent that carries the fingerprint of that work. A pull request opened by hand gets a fingerprint of its own at its first repair.

## Form

A fingerprint is the issue title's sigil at first dispatch, a hyphen, and the first six hex digits of the FNV-1a hash of the repository and issue key joined by `#`, such as `acme/widgets##274` or `acme/widgets#OPS-12`. The result reads like `dmstplch-3f9a2c`. A title without consonants falls back to the issue key. FNV-1a gives the same hash on every Rust release, so the same issue mints the same hash after a restart.

The daemon mints the fingerprint once, at the first launch for an issue, and stores it in the ledger's `fingerprints` table. The first fingerprint recorded for an issue wins. Every later launch reads the stored value and never recomputes it, so renaming the issue changes nothing. The spec agent, the implementing agent, and every repair agent for one issue share its fingerprint. Snag fingerprints in [[Self-repair loops]] are a different thing that uses the same hash.

## Pull request fingerprints

[[CI repair]] and conflict hand-over repair every pull request in the project's filter, so they need a fingerprint for a pull request that no agent opened. The first rule that matches gives it:

1. A pull request from a fork gets no fingerprint.
2. When an [[Archons|archon]] owns the head branch, the fingerprint of its worktree is used, whatever the body says.
3. A fingerprint stored for the pull request itself is used.
4. When the body has no marker and the head branch is the issue's own branch, the issue's stored fingerprint is used. A factory pull request that lost its marker is therefore still repaired. Comments, verdicts, and branch-update notices for it reach no agent until the marker is back in the body. When another open pull request carries that marker, the pull request is refused.
5. When the body has a marker, the marker must name a fingerprint stored for an issue, and no other open pull request may carry it. Otherwise the pull request is refused and never gets a new fingerprint.
6. When the body has no marker and the issue passes the [[Pickup filter]], the daemon mints a fingerprint from the pull request's number and title.

The daemon stores a new fingerprint in the ledger's `pull_request_fingerprints` table before it opens the worktree, and the first one recorded wins. The fingerprint belongs to the pull request and not to its issue, so two pull requests for one issue get two agents and two worktrees, and neither reaches the issue's implementing agent. The daemon does not write a marker into the body of such a pull request.

## Carriers

| Carrier | Where | Written by |
|---|---|---|
| Ledger | `fingerprints` row per repository and issue | the daemon, at the first launch |
| Ledger | `pull_request_fingerprints` row per repository and pull request | the daemon, at the first repair of a pull request that no issue's fingerprint covers |
| Ledger | `archon_worktrees` row per repository and branch | the daemon, when it makes a worktree for an archon |
| Agent terminal | `egregore.fingerprint` label | the daemon, at every launch |
| Worktree | `egregore-fingerprint` file in the worktree's git directory | the daemon, at the first launch in the worktree, or when it makes the worktree for an archon |
| Pull request | `<!-- egregore:fingerprint <fp> -->` as the last line of the body, below any [[triage review#Model attribution marker\|model attribution marker]] | `egregore pr open` |

The worktree file sits in the git directory, so it is never committed or shown by `git status`. The prompts tell each agent to keep the marker when it edits the pull request body.

## Routing

- **Pull request work:** a pull request carries the fingerprint stored for it. Otherwise it carries one only when its body's marker names a fingerprint the ledger holds for an issue of that repository, and no other open pull request there carries the same marker. A pull request from a fork carries none, and a marker copied into one does not count as shared. A marker copied from elsewhere counts as none, and so does a marker two open pull requests share, so a copied body never draws an agent to the wrong branch. [[CI repair]], [[Merge queue|conflict hand-over and branch-update notices]], [[Stacked pull requests|stacked notices]], verdict handover, and [[Comment hand-over]] go to the live agent labelled with that fingerprint. Without a live agent, CI repair, conflict hand-over, and comment hand-over launch one in the checkout of the work's branch whose git directory carries the fingerprint. CI repair and conflict hand-over create a `pr-<number>` worktree when the branch is checked out nowhere, and a comment waits. When the branch is checked out only in a checkout without the fingerprint, such as the main checkout, the work waits with a daemon log line naming that checkout. That worktree starts at the pull request's pushed head and tracks `origin/<head>`.
- **Archon work:** work on a branch that an archon owns goes to the archon's mailbox, and never to a terminal. See [[Archons#Work on an open pull request]].
- **Issue work:** a comment on an issue goes to the agent carrying the issue's stored fingerprint. Spec hand-over launches the implementing agent with the spec agent's fingerprint, and waits when the issue has none.
- **One live agent per fingerprint:** dispatch does not launch an agent for an issue whose fingerprint a live agent carries. When the ledger holds no fingerprint for an issue whose worktree carries one, dispatch takes the worktree's. When the two disagree, the issue waits and `egregore status` names the worktree. Spec hand-over waits while an agent other than the spec agents it closes carries it. An agent in `error` still holds its fingerprint: its work waits, with a daemon log line asking the maintainer to close it, and no second agent starts beside it. Branch-update and stacked notices for it stay pending until the maintainer resumes it.
- **After a stall:** a stopped agent whose [[Stall watch#After a stop|stall]] is open holds the fingerprint, although its terminal is closed. No other agent starts on the work until the stall ends. The session or the new agent that goes on carries the same fingerprint.
- **No fingerprint:** CI repair and conflict hand-over leave a pull request alone when its marker is refused. A comment is skipped once, with a log line saying its work carries no fingerprint. A branch-update or stacked notice concludes without a message. A terminal without the label, such as an agent the maintainer started by hand, never receives work. Neither does the main checkout.

Before an agent starts in a worktree, the daemon reads the worktree's fingerprint file. A worktree without one, such as one the launch just created or one left from before fingerprints, takes the work's fingerprint. A file that names another fingerprint refuses the launch, and the daemon logs the failure.

Work claimed before fingerprints existed has no ledger row, so it gets no agent until the maintainer finishes or restarts it. There is no migration.

## See also

- [[Agent terminals and Herdr]]
- [[Archons]]
- [[Daemon reconcilers]]
- [[SQLite ledger]]
- [[file and open]]
- [[status]]
