---
summary: How a new comment on a pull request or issue reaches the agent working on it.
tags: [egregore/workflows]
---
# Comment hand-over

Each daemon pass gives every new comment on a pull request or issue to the agent working on it, so a maintainer steers an agent by commenting where the work lives.

- **Which comments:** conversation comments, review bodies, and inline review comments on GitHub, and every note in a GitLab discussion except system notes. The daemon reads comments on open pull requests whose head branch is checked out, and on GitHub, GitLab, and Forgejo issues whose `egregore/issue-<n>` branch is checked out. A comment on anything else waits for no agent. Linear comments stay out of scope.
- **Who may steer:** only an author with write access. On GitHub that is a collaborator permission of `admin` or `write`. On GitLab it is the Developer role (access level 30) or higher. The daemon skips a comment from anyone else and logs the skip once.
- **The agent's own comments:** every agent ends each comment it posts on the forge with a hidden marker, `<!-- egregore:agent issue-<n> -->` for an issue's agent (`issue-<KEY>` on Linear) or `<!-- egregore:agent pr-<n> -->` on a branch that names no issue. Above the marker stands the visible signature from the `comment-signature` [[Templates#Comment signature|template]], filled in with the agent's model. The kickoff, CI repair, conflict, and comment prompts and the message about a change that review triage sent back show both, and `egregore spec submit --blocked` appends them. When the template cannot be read, the daemon logs the error and uses the one that egregore ships. A message to a live agent takes the model from the label on its terminal. The daemon skips a comment carrying the marker of the agent it would go to and logs the skip once. A comment carrying another agent's marker still reaches this one. The [[Decision-model lints#In CI|lint report]] is skipped too, since CI repair hands it over.
- **Routing:** a comment on a pull request goes to the agent carrying the pull request's [[Fingerprints|fingerprint]]. A comment on an issue goes to the agent carrying the issue's fingerprint, together with comments on pull requests that carry the same fingerprint. A comment on work without a fingerprint is skipped once, with a log line saying its work carries no fingerprint.
- **Archons:** comments on a pull request whose branch an [[Archons|archon]] owns go to its mailbox, on no slot.
- **Hand-over:** comments for one fingerprint travel together, oldest first. Each entry names the author, the kind of comment, its link, the file and line of an inline comment, and quotes the text. An idle or done agent carrying the fingerprint receives them with `hc send`. When no live agent carries it, the daemon launches one in the checkout whose git directory carries it, with the comments in its prompt, on an entry from the `implementation` pool, as CI repair does. A busy agent receives them on a later pass, and a message for an idle agent waits for a [[Harness slots|slot]] on its harness.
- **After a stall:** comments on work whose [[Stall watch#What an open stall holds|stall]] is open wait for the agent that goes on.
- **Once only:** the ledger records each comment it hands over or skips, so a comment reaches an agent once, across daemon restarts too. The comment cursor advances each pass but never past the oldest comment still waiting for a busy agent or a slot. A project's first pass only sets the cursor, so no agent receives a backlog of old comments.

## See also

- [[Fingerprints]]
- [[Templates]]
- [[Harness slots]]
- [[Daemon pass]]
- [[Stall watch]]
- [[Stacked pull requests]]
