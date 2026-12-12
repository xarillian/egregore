---
summary: Draws each project's dependency graph from its tracker as a page and a Herdr tab, and the daemon keeps it current.
tags: [egregore/commands]
---
# graph

Usage: `egregore graph [--all] [--config <path>] [--dir <path>] [--herdr]`

`egregore graph` chooses its projects by the same rules as `egregore daemon run`. For each project it reads the issues and their blocking relations from the tracker and writes two files under `--dir` (default `$XDG_STATE_HOME/egregore/graphs`):

- `<owner>/<name>.html`: a self-contained page for a browser, with its font, styles, and script inside.
- `<owner>/<name>.json`: the drawing that the Herdr tab reads.

The command prints the path of each page. It leaves a file alone when it already holds the same graph. Neither file carries a timestamp, so a rerun against an unchanged tracker changes nothing.

## Which issues are listed

The graph lists the project's open issues and every issue that blocks one of them, in any state and any project:

| Tracker | Project |
|---|---|
| GitHub | The repository. |
| GitLab | The project. GitLab lists links one issue at a time, so the command reads one page of links for each listed issue and for each blocker. |
| Linear | The `[pickup]` project, or else the `tracker.team_key` team. |

A finished issue shows only when it blocks an open issue. `[graph] finished = true` in the [[Project manifest]] lists every finished issue of the project, which suits a project with an end. Without it, the command prints a note under each project, and the legend's **Finished** entry carries the same note as a tooltip.

## What the graph shows

- **Boxes.** Each issue shows its key, status, title, and what holds it. The title is lowercased and shortened, and the tooltip holds it whole. The bar under the key takes the issue's progress colour, and a glyph repeats it: an open square for not started, a yellow triangle for started, and a blue circle for finished. Clicking a box opens the issue in the tracker.
- **Arrows.** Each arrow is one blocking relation, from the blocker to the issue it blocks, and each relation between drawn issues has exactly one arrow. Arrows turn only at right angles, and each one runs in a lane of its own.
- **Stages.** Columns run left to right, and each issue sits in a column right of every issue that blocks it, so every arrow points right. An arrow that skips a column runs between rows, never through a box.
- **Outside issues.** An issue outside the project that blocks a listed issue has a red dashed frame and `outside` before its status.
- **Holds.** The line under the title comes from the relations alone: `unblocked`, `waits on #12`, `held by ENG-7 outside` when an unfinished outside issue blocks it directly or through other unfinished issues, or `in a cycle with #3, #4`.
- **Cycles.** Issues that block each other in a cycle share a column. Their arrows are dashed red and turn back into the right edge of the issue they block. A cycle does not stop the build.
- **Loose issues.** Issues that neither block nor wait on another sit on a shelf below the graph, under a rule.
- **Bottlenecks.** A bottleneck is an issue in one stage that at least three unfinished issues of the next stage wait on directly, so the work narrows to that one issue. The **bottlenecks** button appears when the graph has one. It lights each bottleneck and the next-stage issues that wait on it, fades the rest, and replaces the status with `blocks <n>`.

Pointing at an issue lights everything it waits on and everything that waits on it, and fades the rest. The page's colours, named above, follow the system's light or dark setting. The Herdr tab keeps the same shapes and takes its colours from the Herdr theme: a started issue takes the colour Herdr gives a working agent, a finished issue the colour of a done agent, and an outside issue or a cycle the colour of a blocked agent. The traced chain takes the theme's accent.

## Zoom and pan

| Action | Page | Herdr tab |
|---|---|---|
| Zoom | The −, fit, and + buttons, Ctrl and the wheel, a pinch, or `+`, `-`, and `0` | The −, 100%, and + buttons, Ctrl and the wheel, or a pinch |
| Pan | Drag, or scroll | Drag, or scroll |
| Bottlenecks | The button, or `b` | The button |

Zoom stays between 30% and 400%.

## Herdr

`--herdr` installs the `egregore-graph` mod and opens each graph in a tab of the open [[Herdr]] window, named `<owner>/<name> graph`. The tab draws the graph natively from the JSON file and redraws it when the file changes. The flag also installs the Jost font that both views use into `$XDG_DATA_HOME/fonts/egregore`. Herdr reads fonts only when it starts, so the command says to restart Herdr when it adds the font.

## Daemon

At the end of each pass, `egregore daemon run` rebuilds every project's graph in the default folder. It logs `Rebuilt the <owner>/<name> dependency graph at <path>.` only when a file changed, so a status or relation change in the tracker shows up in the files and in [[Daemon log and console|daemon.log]]. A failed tracker read logs the failure and leaves the files as they were.

## See also

- [[run]]
- [[Daemon pass]]
- [[Herdr]]
- [[Project manifest]]
