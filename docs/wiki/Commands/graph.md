---
summary: Writes each project's dependency graph as JSON from its tracker, which Home in the window draws.
tags: [egregore/commands]
---
# graph

Usage: `egregore graph [--all] [--config <path>] [--dir <path>]`

`egregore graph` chooses its projects by the same rules as `egregore daemon run`. For each project it reads the issues and their blocking relations from the tracker and writes `<owner>/<name>.json` under `--dir` (default `$XDG_STATE_HOME/egregore/graphs`).

The command prints the path of each drawing. It leaves a file alone when it already holds the same graph. The output carries no timestamp, so a rerun against an unchanged tracker changes nothing.

The **Graph** view of [[Desktop window#Home page|Home]] draws the graph of the queue.

## Which issues are listed

The graph lists the project's open issues and every issue that blocks one of them, in any state and any project:

| Tracker | Project |
|---|---|
| GitHub | The repository. A blocker that is closed or in another repository is not among the open issues, so the command reads those blockers by id in a second request. GitHub charges points for each list inside a list, and the blockers of every blocker in one query cost 26 points a page instead of 1. |
| GitLab | The project. GitLab lists links one issue at a time, so the command reads one page of links for each listed issue and for each blocker. |
| Linear | The `[queue]` project, or else the `tracker.team_key` team. |

A finished issue shows only when it blocks an open issue. `[graph] finished = true` in the [[Project manifest]] lists every finished issue of the project. Without it, the command prints a note under each project.

## What the graph shows

- **Boxes:** Each issue shows its key, status, title, and what holds it.
- **Arrows:** Each arrow is one blocking relation, from the blocker to the issue it blocks, routed orthogonally.
- **Stages:** Columns run left to right, and each issue sits right of every issue that blocks it.
- **Outside issues:** An issue outside the project that blocks a listed issue is marked as `outside`.
- **Cycles:** Issues that block each other in a cycle share a column. A cycle does not stop the build.
- **Loose issues:** Issues that neither block nor wait on another sit on a shelf below the graph.

## Daemon

At the end of each pass, and at each observation of a paused daemon, the daemon rebuilds every project's graph in the default folder and updates `GraphRegistry` served by `GraphViewer`. It writes the drawing only when it changed. A failed tracker read logs a fault and leaves the drawing as it was.

## See also

- [[run]]
- [[Daemon pass]]
- [[Desktop window]]
- [[Capabilities and IPC]]
- [[Project manifest]]
