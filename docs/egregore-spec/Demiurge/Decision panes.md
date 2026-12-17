---
summary: The three Herdr panes that showed decisions, file approvals, and spec reviews before the daemon interface replaced them.
tags: [egregore/demiurge]
---
# Decision panes

Bare `egregore` no longer opens these panes. The maintainer answers in the [[Daemon interface]] instead. The Herdr mod below still installs on every start.

The maintainer answers decisions in three Herdr panes docked to the right of `egregore-demiurge` in its tab, stacked from top to bottom: **Decisions**, **Approvals**, and **Specs**. Each is a Herdr app mod, `herdr/mods/egregore` in the repository, that `egregore` installs into `<herdr-app home>/mods/egregore` (`HERDR_APP_HOME`, else `~/.config/herdr-app`) on every start. One mod serves all three panes; the `view` prop picks the pane and the `egregore` prop names the binary it runs. The panes read the ledger only through the `egregore` commands below, watch the ledger's folder to refresh when it changes, and refresh every 30 seconds besides. They take their colors, font, and size from the Herdr theme and settings, so a theme change restyles them as it happens.

## Decisions

Each card holds one pending decision from `egregore decision list --format json`, laid out by the scheme in [[ask, decisions, and answer]]: the issue and its title, the question, why now, the options with the recommended one marked, the background, and links to the issue, the open pull request on the agent's branch, and the asking agent's terminal. Submitting the text box runs `egregore decision answer <id> -- <text>`, which records the answer and sends it to the agent, and the card leaves. Unsent drafts survive a refresh.

The **History** tab lists answered decisions with the newest answer first (number, issue, question, answer, and when it was answered) from `egregore decision history --format json`, and its search box passes `--find` to keep a decision by number or by words in its question or answer.

## Approvals

Each card holds one request from `egregore decision ask --file`. Each file's reason is the largest text on the card, with its path beneath it, under the issue and its title, followed by the background the agent gave. **Approve** and **Refuse** run `egregore decision answer <id> --verdict approve|refuse -- <note>` with the optional note. An empty pane shows only its title.

## Specs

Each card is a spec waiting inside its review window, from `egregore spec pending --format json`: the issue link, a link to the spec agent's terminal, and a countdown to the hand-over, which comes the project's `[spec] review_minutes` after submission. A card leaves when the demiurge records a review or the window closes. The pane has no review controls; reviews stay with the demiurge (see [[Spec review gate]]).
## Opening and reopening

The three panes are Herdr splits of one column, so they share its height: dragging the border between two panes resizes both, no pane covers another, and each scrolls its own cards. `egregore` opens any pane that is missing, each in its place in the stack: below the nearest open pane above it, or, with none above, below the nearest one beneath and then swapped above it, since Herdr splits only right or down. With no pane open, the first docks right of the demiurge. Before the [[Daemon interface]], running `egregore` reopened a closed pane and left open panes alone. The ledger keeps each pane's Herdr pane ID as a `herdr-pane` effect, and a pane counts as open while Herdr still knows that ID.

## See also

- [[ask, decisions, and answer]]
- [[Notifications and decisions]]
- [[Demiurge]]
- [[Herdr]]
