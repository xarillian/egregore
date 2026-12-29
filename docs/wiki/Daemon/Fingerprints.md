---
summary: The fingerprint that ties an issue's agents, worktree, and pull request together, and how the daemon routes work by it.
tags: [egregore/daemon]
---
# Fingerprints

A fingerprint names one piece of factory work: an issue with its agents, worktree, and pull request. The daemon sends work only to an agent that carries the fingerprint of that work. A pull request, branch, or checkout that carries no fingerprint gets no agent.

## Form

A fingerprint is the issue title's sigil at first dispatch, a hyphen, and the first six hex digits of the FNV-1a hash of the repository and issue key joined by `#`, such as `acme/widgets##274` or `acme/widgets#OPS-12`. The result reads like `dmstplch-3f9a2c`. A title without consonants falls back to the issue key. FNV-1a gives the same hash on every Rust release, so the same issue mints the same hash after a restart.

The daemon mints the fingerprint once, at the first launch for an issue, and stores it in the ledger's `fingerprints` table. The first fingerprint recorded for an issue wins. Every later launch reads the stored value and never recomputes it, so renaming the issue changes nothing. The spec agent, the implementing agent, and every repair agent for one issue share its fingerprint. Snag fingerprints in [[Self-repair loops]] are a different thing that uses the same hash.

## Carriers

| Carrier | Where | Written by |
|---|---|---|
| Ledger | `fingerprints` row per repository and issue | the daemon, at the first launch |
| Agent terminal | `egregore.fingerprint` label | the daemon, at every launch |
| Worktree | `egregore-fingerprint` file in the worktree's git directory | the daemon, at the first launch in the worktree |
| Pull request | `<!-- egregore:fingerprint <fp> -->` as the last line of the body, below any [[triage review#Model attribution marker\|model attribution marker]] | `egregore pr open` |

The worktree file sits in the git directory, so it is never committed or shown by `git status`. The prompts tell each agent to keep the marker when it edits the pull request body.

## Routing

- **Pull request work:** a pull request carries a fingerprint only when its body's marker names a fingerprint the ledger holds for that repository, and no other open pull request there carries the same marker. A marker copied from elsewhere counts as none, and so does a marker two open pull requests share, so a copied body never draws an agent to the wrong branch. [[CI repair]], [[Merge queue|conflict hand-over and branch-update notices]], [[Stacked pull requests|stacked notices]], verdict handover, and [[Comment hand-over]] go to the live agent labelled with that fingerprint. Without a live agent, CI repair, conflict hand-over, and comment hand-over launch one in the checkout of the work's branch whose git directory carries the fingerprint. CI repair alone creates a `pr-<number>` worktree when the branch is checked out nowhere. When the branch is checked out only in a checkout without the fingerprint, such as the main checkout, the work waits with a daemon log line naming that checkout. That worktree starts at the pull request's pushed head and tracks `origin/<head>`.
- **Issue work:** a comment on an issue goes to the agent carrying the issue's stored fingerprint. Spec hand-over launches the implementing agent with the spec agent's fingerprint, and waits when the issue has none.
- **One live agent per fingerprint:** dispatch does not launch an agent for an issue whose fingerprint a live agent carries. When the ledger holds no fingerprint for an issue whose worktree carries one, dispatch takes the worktree's. When the two disagree, the issue waits and `egregore status` names the worktree. Spec hand-over waits while an agent other than the spec agents it closes carries it. An agent in `error` still holds its fingerprint: its work waits, with a daemon log line asking the maintainer to close it, and no second agent starts beside it. Branch-update and stacked notices for it stay pending until the maintainer resumes it.
- **No fingerprint:** CI repair and conflict hand-over leave the pull request alone. A comment is skipped once, with a log line saying its work carries no fingerprint. A branch-update or stacked notice concludes without a message. A terminal without the label, such as an agent the maintainer started by hand, never receives work. Neither does the main checkout.

Before an agent starts in a worktree, the daemon reads the worktree's fingerprint file. A worktree without one, such as one the launch just created or one left from before fingerprints, takes the work's fingerprint. A file that names another fingerprint refuses the launch, and the daemon logs the failure.

Work claimed before fingerprints existed has no ledger row, so it gets no agent until the maintainer finishes or restarts it. There is no migration.

## See also

- [[Agent terminals and Herdr]]
- [[Daemon reconcilers]]
- [[SQLite ledger]]
- [[file and open]]
- [[status]]
