---
summary: Draws each project's dependency graph from its tracker as a Herdr tab, and the daemon keeps it current.
tags: [egregore/commands]
---
# graph

Usage: `egregore graph [--all] [--config <path>] [--dir <path>] [--herdr]`

`egregore graph` chooses its projects by the same rules as `egregore daemon run`. For each project it reads the issues and their blocking relations from the tracker and writes the drawing that the Herdr tab reads to `<owner>/<name>.json` under `--dir` (default `$XDG_STATE_HOME/egregore/graphs`).

The command prints the path of each drawing. It leaves a drawing alone when it already holds the same graph. The drawing carries no timestamp, so a rerun against an unchanged tracker changes nothing.

## Which issues are listed

The graph lists the project's open issues and every issue that blocks one of them, in any state and any project:

| Tracker | Project |
|---|---|
| GitHub | The repository. |
| GitLab | The project. GitLab lists links one issue at a time, so the command reads one page of links for each listed issue and for each blocker. |
| Linear | The `[pickup]` project, or else the `tracker.team_key` team. |

A finished issue shows only when it blocks an open issue. `[graph] finished = true` in the [[Project manifest]] lists every finished issue of the project, which suits a project with an end. Without it, the command prints a note under each project, and the legend's **Finished** entry carries the same note as a tooltip.

## What the graph shows

- **Boxes.** Each issue shows its key, status, title, and what holds it. The title is lowercased and shortened, and the tooltip holds it whole. The bar under the key takes the issue's progress colour, and a glyph repeats it: an open square for not started, a triangle for started, and a circle for finished. Clicking a box opens the issue in the tracker.
- **Arrows.** Each arrow is one blocking relation, from the blocker to the issue it blocks, and each relation between drawn issues has exactly one arrow. Arrows turn only at right angles, and each one runs in a lane of its own.
- **Stages.** Columns run left to right, and each issue sits in a column right of every issue that blocks it, so every arrow points right. An arrow that skips a column runs between rows, never through a box.
- **Outside issues.** An issue outside the project that blocks a listed issue has a dashed frame in the trouble colour and `outside` before its status.
- **Holds.** The line under the title comes from the relations alone: `unblocked`, `waits on #12`, `held by ENG-7 outside` when an unfinished outside issue blocks it directly or through other unfinished issues, or `in a cycle with #3, #4`.
- **Cycles.** Issues that block each other in a cycle share a column. Their arrows are dashed in the trouble colour and turn back into the right edge of the issue they block. A cycle does not stop the build.
- **Loose issues.** Issues that neither block nor wait on another sit on a shelf below the graph, under a rule.
- **Bottlenecks.** A bottleneck is an issue in one stage that at least three unfinished issues of the next stage wait on directly, so the work narrows to that one issue. The **bottlenecks** button appears when the graph has one. It lights each bottleneck and the next-stage issues that wait on it, fades the rest, and replaces the status with `blocks <n>`.

Pointing at an issue lights everything it waits on and everything that waits on it, and fades the rest.

## Colours

The tab takes every colour from the Herdr theme:

| Part of the graph | Theme colour |
|---|---|
| Ground | `background` |
| Text, frames, and arrows | `foreground` |
| Started issues | `working`, the colour of a working agent |
| Finished issues | `done`, the colour of a done agent |
| Trouble: outside issues and cycles | `blocked`, the colour of a blocked agent |
| The traced chain | `accent` |
| Stage rules and the shelf rule | `border` |

## Zoom and pan

| Action | Input |
|---|---|
| Zoom | The −, 100%, and + buttons, Ctrl and the wheel, or a pinch |
| Pan | Drag, or scroll |
| Bottlenecks | The button |

Zoom stays between 30% and 400%.

## Herdr

`--herdr` installs the `egregore-graph` mod and opens each graph in a tab of the open [[Herdr]] window, named `<owner>/<name> graph`. The tab draws the graph natively from the JSON file and redraws it when the file changes. The flag also installs the Jost font that the tab uses into `$XDG_DATA_HOME/fonts/egregore`. Herdr reads fonts only when it starts, so the command says to restart Herdr when it adds the font.

## Daemon

At the end of each pass, `egregore daemon run` rebuilds every project's graph in the default folder. It logs `Rebuilt the <owner>/<name> dependency graph at <path>.` only when the drawing changed, so a status or relation change in the tracker shows up in the drawing and in [[Daemon log and console|daemon.log]]. A failed tracker read logs the failure and leaves the drawing as it was.

## See also

- [[run]]
- [[Daemon pass]]
- [[Herdr]]
- [[Project manifest]]
