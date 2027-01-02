# egregore app

<!-- Written by the egregore app on every start. Edits here are overwritten. -->

If `AGENTS.local.md` is in this folder, read it too: the person's own notes
on their setup (what they changed and how they like it). egregore never writes
or replaces it; put lasting notes about this machine's setup there.

This folder is **the egregore app's whole interface, as files**. The egregore app
is a desktop app for terminals and coding agents, and it redraws itself from
these files while it runs: change a layout, a key or a panel here and the
window follows within a second. Shipped layouts and mods are egregore's:
change settings for look, or clone before editing structure/code (see Layouts).
When someone asks for something ("a sidebar
of my PRs", "give ctrl+1 back to the shell", "make it warmer", "move the
agents list to the right"), you do it by editing these files or writing a
mod. Nothing in the default interface is special: the spaces sidebar, the
agents list, the tab bar, menus, dialogs and notifications are built
from the same parts you have.

## Two programs

- **`egregore-ui`**, the window: spaces, tabs, layouts, panels.
- **herdr-core (`hc`)**, which runs every terminal and agent. They keep
  running when the window closes or updates. You can use `hc` yourself:
  start a terminal, read its screen, send it text, wait for an agent
  (`hc --help`). The egregore app is one client of it.

`egregore-ui` controls this app; `hc` controls herdr-core.

## What you can and can't do

You can: rearrange and restyle the whole window (layouts), rebind any key,
write panels (mods) that list, filter and act on spaces, tabs, agents
and terminals, open dialogs, popups and floating blocks, show a live
terminal inside a block, run any app command, run programs (`exec`) and
fetch URLs, keep state per mod or shared between mods, animate natively.

You can't: use HTML, CSS, a web view, Node APIs or `setTimeout`; draw
outside your block except through overlays; change how a terminal itself
draws text; read or change other mods' code at run time.

## What mods are written in

Mods use **gpui-kit** (its gpui-shell): JavaScript that describes **GPUI**
elements, a native GPU UI (`div()`, flex, children,
`.on_click`). There's no DOM: the script describes, Rust draws. Background:
https://gpui-kit.com. The egregore app carries its own copy with additions
(`frames`, `loop`), so **the type files here are the truth**:
`gpui-kit.d.ts` for elements, `herdr.d.ts` for the app's data and
commands, and `egregore.d.ts` for egregore's config, daemon, and board. They're rewritten on every start to match this
version.

## Changing things safely

- Edits apply at once. If a file is invalid, the app keeps the last good
  version and writes why to `<name>.error` (`layout.error`, `keys.error`,
  `settings.error`, `programs.error`). Check after every edit.
- `egregore-ui check <mod folder>` loads a mod once and checks its initial
  description and eager native elements, including virtual lists and motion.
  It does not lay out the mod or run deferred rows, nested renders, or later
  async states. Never call a mod done without a passing check; also try it
  in the app.
- **Escape hatch:** `ctrl-alt-shift-escape` always works: it sets the shown
  layout and `keys.json` aside (`*.reset-<time>`) and goes back to the
  default `main` layout. Nothing can rebind it.

## Seeing the window

`egregore-ui shot [file.png]` saves the current window frame as a PNG
and prints its absolute path (default: `egregore-shot.png` in your current
folder). Use it when debugging mod UIs: inspect spacing, colors, terminal
images, overlays, popups and floats. It captures the app, not the desktop,
at the window’s physical pixel size, even when covered or minimized. No
screen-recording permission is needed. egregore must be running; before its
first frame or during GPU recovery it reports an error instead of a PNG.
`EGREGORE_UI_HOME` selects which running window to ask, as with `status`.

## The files

| File | What it decides | Applied |
|---|---|---|
| `layouts/<name>.json` | the window and its whole look: blocks, theme, fonts, backgrounds, pane frames; one file per layout (`main`, `terminals`, `win98`, any you add) | live |
| `keys.json` | what every key does | live |
| `settings.json` | the person: zoom, sounds, fonts, layout options, worktree directory | live |
| `mods/<name>/` | panels: small JavaScript programs | live (hot reload) |
| `dashboards/` | the Metrics page's dashboards: the person's own, and in `dashboards/<mod>/` their copies of those that a mod ships | live |
| `AGENTS.local.md` | the person's notes on their setup, for agents | never written by egregore |
| `programs.json` | how programs show (name, icon, tile), on top of the built-in table | live |
| `messages.ftl` | the window's own text, on top of the shipped one in `locales/` | live |
| `locales/en-US/` | the shipped text of the window, with the ID of each message | rewritten by egregore on every start: put yours in `messages.ftl` |
| `mod-api-changelog.md` | what each version of the mod API removed, changed, or deprecated | rewritten by egregore on every start |
| `icons/` | the shipped program icons | written by egregore (put your own elsewhere) |
| `frame/` | the app's own screens (welcome, ...) | rewritten by egregore on every start: don't edit, it won't stick |
| `view.json` | this screen's selected space/tab/pane, zoom, settled tabs, recent spaces and seen attention | written by egregore |
| `shared.json`, `data/`, `seen.json`, `installed.json`, `window.json`, `windows.json` | mod state, bookkeeping, where the window was (size, maximized), mods' windows (spots, kept ones) | written by egregore |

Shared state is saved atomically in the background, with the latest change winning.
If `shared.json` is invalid, egregore logs a warning and keeps it as
`shared.json.corrupt-<time>` before starting empty.
`egregore-ui check` uses empty shared state in memory and leaves this file untouched.

## The model: spaces, tabs, terminals

Every layout shows the same world; a layout may show less, never a
different one. Each machine keeps its spaces, tabs and splits in its core's
`herdr-app` document, which Herdr reads too. Connected screens share that layout and live terminals,
not their focus, zoom or attention. Use commands to change structure; there
is no `spaces.json`. On simultaneous edits the newest accepted document wins
(no merging); structural commands fail while that machine's layout is unavailable.
Mod pane props are stored as given, never machine-qualified. Space order is local
machine first, then machines by name; `space.move` stays inside its machine's block.
In the expanded Spaces sidebar, drag a space to reorder it within its machine;
the highlighted line shows where it will land.

- A **space** is a place to work, on one machine: this one, or another
  from `hc machine ls` (`spaces()[i].machine`). egregore leaves out machines
  added with `--temp` (an agent's short-lived sandbox): no spaces, not in
  `machines()`, and mods listing machines skip `temporary`. Names work as in egregore:
  a space nobody named is called after where its first terminal is now
  (its repo, else its folder, `~` at home) and follows it; once named
  (`space.rename`), the name stays; renaming to "" goes back.
  `spaces()[i].named` says which. Where a space is now is its terminals'
  live folders (`panes()[i].cwd`), not the folder it was made in: new
  tabs start where its focused pane is, and the default mods take a
  space's repo from its first terminal.
  If starting in an inherited folder fails, new spaces, tabs and splits retry in
  that machine's home. Explicit invalid folders still fail.
- A **tab** is a piece of work in a space: its terminals and how they're
  split right and down. One nobody named is called by its place (1, 2,
  ...), as in egregore; `tab.rename` names it ("fix login"). A space
  has one or more; closing the last one closes the space (it stays in
  `recent`).
  The + menu opens agents in unnamed tabs. The tab bar follows the
  agent and shows the shell again after exit. Double-click a tab to set its name.
- A tab can be **settled** (`tab.settle`): put away on this screen, still running;
  `settled` on each tab. The shipped layouts don't use it (they list every
  tab); a mod that does can hide or fold settled tabs. Showing one, or an
  agent in it needing the user, brings it back.
- A **pane** is a terminal on screen, or a **mod** beside them (a markdown
  viewer, a board, a git panel): `pane.split {direction, mod, props}`. A
  mod pane splits, zooms, closes and gets a header like any pane, keeps
  the keyboard when clicked, and is saved with its tab; its `props` tell
  it what to show (a file, a folder). Closing a terminal pane ends its
  terminal, and a program exiting closes its pane, even if egregore was closed.
  Terminal panes are kept by their machine's core (`keep: true`). A lost
  terminal (core crash, reboot, logout) gets a shell in its last folder,
  with the same address; its original command is never run again. Splits
  and mod panes stay. An exited or killed terminal is closed, not restarted.
  Focus, zoom, recent spaces, settled tabs and seen attention stay on this screen.
- Every terminal is a core terminal. egregore labels the ones it starts with
  `herdr.space=<id>` and `herdr.tab=<id>`. **A terminal with those
  labels shows up there**, even one you start yourself:
  `hc run --keep --label herdr.space=<id> --label herdr.tab=<id> -- claude`.
  Labels use ids local to that machine; remote ids shown by the app have a
  `<machine>/` prefix (strip it when writing labels on that machine). Adoption
  also enables core keep; `terminal.park` removes the pane and disables keep.
  When a core change is needed, `terminal.keep` / `terminal.park` acknowledge
  with `pending: true`, then apply after the machine replies; failures show a toast.
  Normal quit waits for pending terminal changes and layout writes; remote waits are bounded.
  An id egregore doesn't know becomes a new space or tab (unnamed: egregore's names).
  Terminals without the labels (another app's) stay out of egregore's
  screens, and so do other machines' terminals, unless egregore started them
  for a space on that machine.
- **Agents** are terminals whose program reports a status (OSC 7501):
  `working`, `blocked`, `idle`, or `done` = finished while the user wasn't
  looking (it becomes `idle` once they look). A space's and a tab's
  status is the most urgent of its agents: blocked > done > working > idle.
- **Sub-agents** are terminals an agent started with `hc run`: the core
  records the starter as `parent` (see `terminals()`). Parent addresses use
  the app's machine names, or a bare ID for this computer, when they can be
  mapped; otherwise they stay as the core reported them. They belong to their
  parent's tab without a pane; the Classic layout's sidebar shows them,
  `terminal.peek` opens one, `terminal.keep` gives one a pane.
  When the shown space is on another machine, the peek's Keep button uses the
  nearest ancestor's space on the terminal's machine, or the first space there
  if no ancestor has a pane there. Keep is hidden if that machine has no space.
  Ctrl-click (Cmd-click on macOS) a live terminal address in terminal text to
  peek at it. Bare addresses refer to the machine of the terminal showing them;
  use `machine/address` for another machine. Names and non-live addresses aren't links.
- **Agent navigation order** belongs to the mods. A mod displaying agents calls
  `setAgentOrder(list.map(a => a.address))` on render so `agent.next`,
  `agent.prev` and `agent.select {index}` (1 = first) use that order. egregore
  keeps the last published order until the next call or app restart,
  skips agents that are gone, and appends unlisted agents in model order.

## Layouts: `layouts/<name>.json`

Each file is one whole window. `layout.switch` (`ctrl-shift-l`) cycles
through them, `layout.switch {name}` picks one; `shared("layout")` is the
shown one's name. The default is `main` ("egregore"). Its sidebar has
search, the pages mods add, the spaces and the running agents (`sheet-side`,
blocks with the prop `look: "pages"`). Its tabs (`sheet-tabs`) open the
new-tab menu and remember the Files or Changes panel per space, closed until
the person opens one there. Right of them,
`daemon-buttons` has Stop, Play and Pause for egregore's daemon. Beside them,
the active tab joins the terminal surface, with Files and Changes beside the
panes when open. `sheet-pane` draws pane headers, with each folder's git
branch, and the banner over the aeon's pane in a window wider than 860 px.
There is no status row. The welcome sets which panels are available in
shared `"workspace.panels"`. `egregore-classic` ("Classic") is the window
`main` was before: spaces grouped by machine, with agents and their helpers.

The sidebar lists an agent by its work: `aeon` first, then egregore's agents
as their stage and number (`impl-528`, from the `egregore.stage`,
`egregore.issue` or `egregore.pull_request` labels, with `egregore.title` on
hover), then every other running agent by its tab. A helper has a row there only
while it is blocked.
A window narrower than 1100 px folds the sidebar to a rail of icons, until
the person folds or unfolds it (`sheet-tabs.fold`, the palette's Fold or
unfold the sidebar).

Under Settings > Look, Pane gaps sets the space between split panes
(off, 4, 8 or 12), and Sidebar button chooses whether the button folds
the sidebar to a rail or hides it. Space marks shows each space as a
color dot or as a colored square with its first letter or leading emoji,
also on the rail. Classic also has Helpers, which sets whether an agent's
helpers start shown or folded; a person's own fold per agent is kept across
restarts, and a helper that needs you always shows. These choices are saved
under `settings.json`'s `layouts.<layout>` as `pane_gaps`, `sidebar_button`,
`space_marks` and `helpers`. The sidebar remembers its size. In Classic,
machine groups remember their folds, the Idle section remembers whether it
is open, and other agent groups fold for the current session.

egregore also ships `terminals` ("Terminals", with tabs in the title bar and
a space picker) and `win98` ("Herdr 98", a desktop in the `win98` mod).
Add a layout by writing a new file. The Files panel supports Windows folder paths with spaces,
parentheses and apostrophes, and preserves Unicode file and folder names
(including Chinese). Directory links expand as folders; their contents load
only when expanded. For either panel, put `bare` in the layout block's
`content.props`. For example,
`"content": { "mod": "files", "props": { "bare": true } }` drops the
panel's border, rounded corners and background so the layout's surface
shows through. It uses a 32 pt header without a line beneath it.

To add the daemon's buttons to another layout, put this block in a row, at least 42 px high. For your own buttons, name
your mod there instead: it reads `daemon()` and calls `setDaemon`.

```json
{ "id": "daemon-buttons", "type": "block", "size": { "px": 144 }, "content": { "mod": "daemon-buttons" } }
```

`sheet-tabs` draws the window's own buttons at its right end. With other blocks right of it, give those buttons a block
of their own, and `sheet-tabs` shows it where the window needs one:

```json
{ "id": "window-buttons", "type": "block", "hidden": true, "size": { "px": 120 },
  "content": { "mod": "sheet-tabs", "props": { "look": "pages", "part": "window-buttons" } } }
```

Personal layouts can also use the shipped `spaces`, `agents`, `tabs`,
`pane`, `workspace-chrome`, and `workspace-status` mods.

**egregore's own layouts and mods are read-only.** They are replaced whole
on every start. Use settings.json for look (fonts, sizes, theme, colors,
sounds), where the layout leaves them unset. egregore (main) has no look of
its own, so your settings decide it; Herdr 98 and Terminals bring their own
look. The theme picker overrides any layout. To change a shipped layout's
look beyond that, or its structure/code, clone it and edit the clone:

```sh
egregore-ui do layout.clone '{"name":"main","as":"my-layout"}'
egregore-ui do mod.clone '{"name":"files","as":"my-files"}'
```

`layout.clone` (Duplicate layout in the palette) copies the layout, its
clicks and its saved options, then switches to the clone. Without `as`,
egregore picks the next free name starting at `<name>-copy`. An explicit name
must be free of both an existing layout and saved choices. If egregore
finds saved choices but cannot copy them, the duplicate starts at defaults
and egregore shows a notice. Automatic rescue copies also carry saved options.
A cloned layout records `cloned_from: {name, version}` and keeps its mod
references. Clones are yours and never updated.

`mod.clone` (Duplicate mod in the palette) defaults to `<name>-copy` and
refuses an existing destination. It rewrites its own `mods/<name>/` asset
paths and self-opening overlay names to the new name. Point your layout's
`content.mod` to the clone to change its code.

If you edit a shipped file anyway, the next start moves it to
`<name>-edited` (a mod folder or layout JSON; a number is added if taken),
copies its layout clicks, restores egregore's version and shows a toast.
A layout that was on screen stays there, under its new name.
No-longer-shipped things go if
untouched, otherwise they stay.

Clicks (sizes, shown/hidden, stack child, floating spots, theme picks,
background, text size, pane header height and border/focus look) live
in `layouts/.state/` and survive restarts. Don't edit those files.
A deliberate layout-file edit beats a click on that field.
`layout.reset {name}` resets a shipped layout and its clicks, keeping its
previous file aside as `<name>.json.old-<time>`.

A layout is a tree of nodes. Four types:

- `block`: shows content. `"content"` is `{ "mod": "<folder>", "props": {...} }`,
  `{ "terminal": "t7" }`, `{ "tab": "active" }` (the shown tab's
  terminals as it arranges them), or `{ "agent": "focused" }`. An agent block
  shows one terminal at full size. It shows the agent chosen by `agent.focus`,
  `agent.select`, `agent.next` or `agent.prev`. Otherwise it shows the focused
  pane's agent or the first agent in navigation order.
- `row` / `column`: children side by side / stacked.
- `stack`: shows one child (`"active": "<child id>"`), with an optional
  `"header"` (a mod that draws tabs, or `"tabs"` for a plain built-in strip).

Properties any node can have:
- `id` (unique; commands use it), `size`: `{ "px": 240 }` or `{ "weight": 2 }`
  (shares of what fixed siblings leave), `min` / `max` (px), `hidden`.
- Paint: `background` (a color; `{ "gradient": ["#2a6cbd", "#0b2a57"], "angle": 165 }`;
  or `{ "image": "backgrounds/sky.jpg", "fit": "cover" | "contain" }`, a path in
  the home folder), `border` (`{ "width": 1, "color": "border" }`), `radius`,
  `shadow` (`"sm" | "md" | "lg"`), `focus` (`{ "border": {...} }` when the
  focused pane is inside).
- Rows, columns and stacks can use `"corners": { "radii": [11, 11, 11, 11], "outside": "chrome" }`.
  Give top-left, top-right, bottom-right and bottom-left radii in px, capped at
  13 before zoom and half the shorter side after zoom. Supply the opaque color
  of the desk behind the corners. Program backgrounds and the unfocused veil
  follow the cut, as do square pane frames along a shared container edge.
  Keep mod backgrounds square where they reach these corners so the curve
  cuts them once. Corners stay off if the cut would touch an inset outline,
  overlap a rounded pane frame, or overlap a descendant with its own radius,
  visible border, visible focus border or shadow. The tab block's pane style
  counts even with no tab or when there is no frame. Any translucent line in
  that style needs an opaque solid frame background. Corners are ignored in
  overlays, under a rounded ancestor, or inside another declaration in effect.
  They are also ignored with blur or a translucent window background, an
  unknown or translucent outside color, or the declaring container's own
  radius, visible border, visible focus border or shadow. Zero radii,
  zero-width lines and fully transparent lines do not count as looks.
  A focus border still counts if its width differs from the resting border.
  Only `sm`, `md` and `lg` count as shadows.
  Pane-drop previews stay square. The curve can trim the scrollbar at the end
  of its track. Hit testing stays rectangular, so leave controls inset.
- `padding`: space inside the node's edge, px: `16` or `[vertical, horizontal]`.
- row/column: `gap` (px between children), `divider` (`{ "width": 1, "color": "border" }`),
  `resizable` (default true: drag the boundary). This applies to that row/column only.
  On a resizable boundary, the divider's optional `hover` color shows while the pointer
  is over it and `active` while dragging (default: `hover`), e.g.
  `{ "width": 1, "color": "#00000000", "hover": "accent" }` shows a line only then.
- `movable` (default true): panes can be dragged by the app's top-center grip within a split tab.
  Unlike `resizable`, it inherits: the nearest explicit ancestor wins, through the
  tab tree and then the layout's tab block and its ancestors. Root `"movable": false`
  opts the layout out. Composition terminal blocks aren't tab panes and never drag.
  Center drop swaps panes; an edge drop places beside it. Escape or dropping outside
  another pane cancels. Zoomed tabs and one-pane tabs don't drag. The grip appears
  on top-edge hover, regardless of the header's position or presence. Only the grip
  starts dragging; header mods don't need drag handlers. `panes()` exposes `movable`.
- `floating`: blocks over this node (below).
- `window_drag: true`: dragging the node moves the window, a double-click
  maximizes it. A mod's own control inside opts out by stopping the press:
  `.on_mouse_down("left", (_e, cx) => cx.stop_propagation())`.
- Root only: `"titlebar": "none"` hides the system title bar so the layout
  draws its own (a bar mod in a `window_drag` block). macOS keeps its window
  buttons over the layout at `"traffic_lights": [x, y]` (px); leave them
  room. Where the system draws no buttons (`window().buttons`, Linux and
  Windows), the bar draws them with `window.minimize`, `window.maximize`, `window.close`.
  Windows' shipped tab bar and system strip use vector window icons, with a
  restore icon when maximized, rather than font glyphs.
- Root only: `"window_blur": true` blurs what's behind the window where the
  system can (macOS, Windows, some Wayland compositors). Colors with alpha
  then show the desktop through frosted glass: make `background` and
  `canvas` transparent and give the sidebar a translucent `chrome`
  (`"#0b102466"`). Nodes with solid colors stay solid.
- Root only: `"title"` is the name Settings shows for this layout (else its file name).
- Root only: `"preview": "layouts/<name>.svg"` (or png): the picture the
  settings screen shows for this layout. Draw one when you make a layout;
  without it the person sees a plain frame. New layouts and `themes/*.json`
  show up in settings by themselves.
- Root only: `"terminal_menu": "my-menu"` chooses the mod for terminal
  right-clicks (including Shift+right-click). Omit it for the shipped `menu`;
  an unknown mod logs a warning and falls back to `menu`. Clone a shipped
  layout before changing this field. Other menus are unchanged.
- Root only: `"link_handlers": ["my-browser", "my-viewer"]` chooses which mods
  handle Ctrl-clicks (Cmd-clicks on macOS) in terminals, in order. Clone a
  shipped layout before adding link handlers.
- Root only: `"toast": "my-toast"` chooses the mod that shows notifications
  (egregore's own and every `notify()`), in place of the shipped `toast`; an
  unknown mod logs a warning and falls back to `toast`. It gets the same
  `props()`: `{title, body, level, icon, action, timeout, overlay}` (`timeout`
  is optional). A mod that hands them to the system instead
  (`exec("notify-send", ...)`) closes itself at once
  with `closeOverlay(props().overlay)`.
- Colors are theme names (`border`, `accent`, `surface`, ...) or `#rrggbb[aa]`.

A personal terminal menu replaces the whole menu; it doesn't merge items.
Create `mods/my-menu/main.js` and `mod.json` (e.g.
`{"place":"none","overlay":{"width":280,"height":100}}`), then set the layout root's
`"terminal_menu": "my-menu"`. It opens as a pointer popup, default 220×260 px;
its `mod.json` overlay width/height override those defaults. It gets
`props()` = `{tab: "pane", target: {pane, terminal}, overlay}`. Always use
`target.terminal` or `target.pane` in actions, not the focused terminal:
right-clicking a different terminal must act on the one clicked. A terminal
shown outside a tab (a layout terminal block, a window) has no pane:
`target.pane` is its block's id, not in `panes()`, so leave out pane items
there, as the shipped menu does. For example:

```js
import { View, div } from "gpui-kit";
import { props, run, closeOverlay } from "herdr";
export default class MyMenu extends View {
  render() {
    return div().id("split-target").child("Split this pane").on_click(() => {
      const {target, overlay} = props();
      closeOverlay(overlay);
      run("pane.split", {pane: target.pane, direction: "right"});
    });
  }
}
```

### Layout options

Add an `options` object at the root of the layout. While the layout is active,
its options appear in file order in the layout's card at the top of Settings > Look.

```json
{
  "options": {
    "compact": { "kind": "switch", "label": "Compact labels", "default": false },
    "detail": {
      "kind": "choice",
      "label": "Details",
      "description": "How much detail the panel shows.",
      "default": "short",
      "choices": [
        { "value": "short", "label": "Short" },
        { "value": "full", "label": "Full" }
      ]
    }
  }
}
```

Keys match `^[a-z_][a-z0-9_]*$`. The key `__proto__` is reserved. Labels
must be nonempty. Switch defaults are booleans. Choices need
two to six distinct, nonempty string values, each with a label, and a
default matching one value. Each option can have a description.
A malformed declaration of a supported kind is a layout error. Unknown
fields are ignored. An unknown kind is skipped and reported in
`layout.error` while the rest of the layout loads.

Mods can read `layoutOptions()` in `render` to get the active layout’s
values. For example, `layoutOptions().compact === true` checks the switch
above. Mods that read the values re-render when they change and keep their
instance state. Only supported declared keys are returned. `layout().options`
keeps the declarations in file order. A layout with no options
returns an empty object.

An option can apply `set` to existing nodes by id. A switch uses `"on"`
and may also give `"off"` an entry. A choice uses its declared values.
Values with no entry use the layout and its saved clicks.

```json
"set": {
  "4": {
    "main": { "content": { "pane": { "gap": 4 } } },
    "meter": { "hidden": true }
  }
}
```

A patch can change visibility, size and limits, gap, padding, divider,
background, border, focus, shadow, radius, corners, and font and terminal
metrics. A tab block can set look fields of its existing `content.pane`,
including `corners`, and look fields of its existing pane header. Each
field replaces its old value. Use `null` to clear an optional field. The
layout reader rejects unknown or ambiguous node ids,
undeclared values, invalid field values, theme changes, and changes to
structure or block content.

The selected value takes effect at once. Its fields win over saved clicks
while it is selected. Show, hide, toggle, and resize commands reject
changes to fields currently set by an option. Affected dividers cannot
be dragged.
Choose a value that leaves a field alone to use the saved click again.
If several selected options set the same field, the last one in file order
wins. Changing options writes their values to settings.json. The layout file
and click state stay separate. `layout()` shows the layout as written
with your clicks. Options that change the layout are not applied in it.
Pass that tree to `layout.set` to edit it as usual. On a personal layout,
`layout.set` writes saved clicks into the file, so a saved Show can make
a missing mod required. Read `layoutOptions()` for the selected choices.

Settings shows which positions need a missing mod. Unavailable positions
cannot be selected. The app uses an available default or another available
position. An optional block can stay hidden until its mod is installed,
even if a Show click was saved. Commands to show, hide or toggle a block
whose mod is missing report the missing mod. The saved click and option
preference return when the mod returns. `layoutOptions()` still reports
the preference.
Older versions that support options but ignore `set` keep the original
controls and show the authored fields. They still count hidden blocks
with absent mods as missing and may fall back to the default layout.

### The look: on the layout, cascading

A layout's own look wins; settings.json fills what it leaves unset.
The theme picker overrides both. These go
on any node, and the nearest node up the tree wins, so the root sets the
layout's look and a block can differ:

```json
{ "id": "root", "type": "row", "theme": "graphite", "colors": { "accent": "#a7b4c6" },
  "font": "Geist Mono", "font_size": 15, "ui_font": "Geist",
  "terminal_padding": [10, 6], "terminal_opacity": 1, ... }
```

- `theme`: `egregore-light`, `egregore-dark`, `graphite`, `ink`, `moss` (dark),
  `paper` (light), or the name of a file in `themes/`; or one for each appearance:
  `"theme": { "light": "paper", "dark": "graphite" }` follows the system's
  light or dark mode (or the person's `appearance`). `app.theme {name}`
  sets the half of the name's lightness. A layout without a theme shows
  settings.json's theme, else `egregore-light` or `egregore-dark`. `colors`
  overrides any theme color by name (see
  `theme()` below), for terminals and panels alike: overrides apply in
  both appearances, so name theme colors (`chrome`, `canvas`) rather than
  writing hex when a layout should work light and dark.
- `themes/<name>.json`: `{ "background", "foreground", "selection",
  "cursor"?, "ansi": [16 colors], "colors"?: {...} }`, all `#rrggbb`; panel
  colors are derived from these, `colors` overrides them. egregore ships
  `egregore-light`, `egregore-dark` and `atom-one-dark`; a file of the same
  name in `themes/` replaces the shipped one. The original unedited Atom One Dark and Win98 theme files
  are upgraded to readable terminal colors; edited theme files are kept.
  A theme named like a layout (`themes/win98.json`) is
  that layout's own: Settings offers it only there.
- `terminal_line_height`: row height multiplier (default 1, clamped to 0.8..2).
  Text stays centred; joining characters, cursors and images follow the rows.
- `terminal_cell_width`: column width multiplier (default 1, clamped to 0.8..2),
  like Ghostty's `adjust-cell-width` as a percentage (`-5%` is 0.95). Glyphs
  are placed in their cells as Ghostty places them.
- `terminal_padding`: space around the terminal grid, in pixels at zoom 1.
  In tab panes with a square frame, full-screen programs on the alternate
  screen fill the padding with the terminal's default background unless one
  single color covers at least 80% of the visible cells. That color stays
  while it covers at least 70% of the visible cells or 80% of the perimeter.
  A different color reaches the padding when it forms a full-width top or
  bottom bar or a full-height sidebar. A short colored accent can interrupt
  that band. Tabs and pills that occupy only part of an edge stay in the grid.
  A terminal also displayed in an agent block keeps its existing padding colors.
- `terminal_scroll_speed`: wheel and trackpad multiplier (default 1, clamped
  to 0.1..5), including mouse reports to programs. Small moves accumulate.
- `font` / `font_size`: the terminals', the Files preview's and the Changes
  diff's (px at zoom 1); `ui_font`: the mods' (their text sizes are their own,
  in px, and follow zoom). Optional: without them a layout uses settings.json's,
  else egregore's (JetBrains Mono 14, Jost).
  egregore (main) leaves these unset; Terminals sets text size 15, and Herdr 98
  brings its own fonts.
  JetBrains Mono, Jost, Geist Mono and Geist ship with egregore; any installed font
  works (a terminal font the machine lacks falls back to JetBrains Mono).
  A layout brings its own fonts: `.ttf`/`.otf` files in a mod's `fonts/`
  folder (or the home's `fonts/`) load at start and on the next look change,
  so a layout and its mod folder travel together (Herdr 98's do: its pixel
  fonts are in `mods/win98/fonts/`).
- `font_weight` (100..900): the terminals' text weight. Default 400
  (Regular); 500 is Medium, 300 Light, using the family's nearest face.
- `font_weight_bold` (100..900): bold terminal weight (default 600), using the nearest face.
- `pane_scrollbars` in settings.json (default `true`): show terminal scrollback
  with a slim thumb and track. Drag the thumb or click the track to jump there.
  With little or no terminal padding, the hit lane overlays the last 8px;
  terminal columns do not change. Hidden in alternate-screen programs.
- `terminal_opacity` (0..1): below 1, the background behind a terminal
  (a pane frame's, the layout's gradient) shows through its text.
- Switching layouts switches the look. The theme menu changes the shown
  layout's root `theme`.
- Today only the root's look applies; a block's own look is coming.

### Pane frames

The tab block says how each pane of the shown tab is wrapped:

```json
{ "tab": "active",
  "pane": { "gap": 6, "radius": 6, "background": "surface",
            "border": { "width": 1, "color": "border" }, "focus": { "width": 1, "color": "accent" },
            "header": { "content": { "mod": "pane" }, "height": 30, "position": "top", "reveal": "always" },
            "lone": false } }
```

- The look applies to every pane; `focus` replaces the border while the
  pane has the keyboard; `gap` is the space between panes.
- For rounded panes with a gap, give the tab block a solid `"background": "chrome"`
  and its pane style `"gap": 6, "corners": { "radii": [11, 11, 11, 11], "outside": "chrome" }`.
  Use the actual tab block background for `outside`, since that is what shows
  in the gap and behind the cut. The four radii and their limits are the same
  as for containers. The border, focus line, terminal padding, opted-in
  header and veil follow the curve when drawn. With `lone: false`, the only
  pane still rounds its content so splitting, zooming or switching tabs
  keeps the same shape. Its frame, header and program-background padding
  keep their usual rules. An empty tab has no pane to round.
  Keep header and pane mod backgrounds square where they reach the curve.
  The cut can trim the end of the scrollbar. Hit testing stays rectangular.
  Pane-drop previews stay square and grips can draw across the curve in
  narrow panes.
  Pane corners are ignored if the tab block's background isn't a matching
  opaque solid color, a node in the tab tree can change the backdrop or has
  its own corners, radius, visible border, focus border or shadow, or the
  pane frame has `radius` or a shadow. A translucent border or focus line
  needs an opaque solid frame background. Blur,
  a translucent window background and a rounded ancestor also disable the cut.
  A container cover in effect takes precedence throughout its subtree,
  including if an overlapping outline prevents the container's cut at paint time.
- `veil`: 0 to 1 (`"veil": 0.4`). Panes other than the tab's selected one
  fade by that much: the terminal's background colour (the theme's
  `background`, ignoring its alpha) is drawn over them at that opacity, so
  their text fades and the look follows the theme. With `terminal_opacity`
  below 1 it also covers what shows through the terminal. A dialog or input
  taking the keyboard doesn't veil the selected pane, and a zoomed tab isn't
  veiled. Clicks go through it.
- `header`: a mod drawn on each pane, one copy per pane, with
  `props().pane` and `props().terminal`. It reads its live facts from
  `panes()` (title, folder, branch, agent status, focused, zoomed, scroll)
  and its buttons run pane commands with that pane (`pane.split`, `pane.zoom`,
  `pane.close`). `scroll` is `{ total, offset, len, from_bottom }` for a
  terminal pane's history viewport (`from_bottom` is 0 at the end; `scroll`
  is null on the alternate screen). Reads get current numbers. Mods refresh
  only on transitions between the end, history, and the alternate screen;
  scrolling and output within one of those states do not refresh them just
  because the numbers changed. Set `"program_background": true` on a header to
  paint the program's resolved solid background under the mod on the
  alternate screen. This works on square tab panes and panes using
  `pane.corners` with a square underlying frame. The mod can choose contrasting text with
  `panes().find(p => p.pane === props().pane)?.program_background`, a live
  `#rrggbb` color including the pane's veil. It is null when the header did
  not opt in or the pane uses its usual fill. The header uses a program-set
  default color only when default-background cells are the color that covers
  the screen under the `terminal_padding` rule and the terminal is opaque.
  On a mixed screen where no color wins, `program_background` is null.
  Keep an opted-in header mod's content inside its header row.
  The mod's own background still draws over the app's fill. `position`: `top` or
  `bottom`; `reveal: "hover"` shows it only while the pointer is on the pane,
  drawn over the terminal so the terminal never resizes. The shipped `pane`
  mod keeps its divider on the terminal-facing edge and reads the frame
  position from `layout()`.
- `lone: true` frames a tab's only pane too (default: only when split).
  Set `"focus_lone": false` in the pane frame to keep the regular border
  when the tab has one pane or a pane is zoomed. The header and the rest
  of the frame still show. By default the focus line shows whenever a
  framed pane has the keyboard.
- `labelled_headers` gives some terminals another header:
  `[{ "label": "egregore.role=aeon", "wider_than": 860, "header": { "content": { "mod": "sheet-pane", "props": { "part": "banner" } }, "height": 118 } }]`.
  The first entry whose `label` (`key=value`) is on the pane's terminal, and
  whose `wider_than` the window's width in logical pixels exceeds, replaces
  `header` for that pane. Leave out `wider_than` for any width.
- A page (`page` in mod.json) has no header.
- Each layout has its own, so one can stay bare while another makes
  every pane a card.

### Floating blocks

```json
"floating": [ { "id": "board", "content": { "mod": "board" }, "edge": "left", "align": "center", "peek": 52 } ]
```

A floating block sits over its node, `edge` (`top`, `right`, `bottom`,
`left`) and `align` along it (`start`, `center`, `end`), 12 px in. It sizes
to its content (render nothing to hide it). People drag it anywhere; on
release it springs to the nearest edge and third, and egregore saves the new
spot. Clicks and hovers on it never reach what's underneath.

`peek` (side edges only) makes it a drawer: only that many px next to the
edge show until it's hovered, then the rest slides out; it slides back a
moment after the pointer leaves. The mod draws one full layout and never
changes it on hover (that's what keeps it smooth): put what should peek
(status, icons) on the edge side of each row.

`"frame": "none"` leaves out that frame and the 5 px, and the block cannot be
dragged: the mod draws all there is to see, as the shipped `undo` mod does.
The block is never wider than its node, so the mod can truncate a long line.

egregore draws the frame around a floating mod (theme background, border,
rounded corners, shadow; accent border while dragged), like a dialog's,
with 5 px above and below. The mod draws only its content, no panel: on a
side, rows can run edge to edge. It reads `placement()`:
`{ edge, align, vertical, hovered, dragging }`. Lay out vertically when
`vertical` (left/right edges), horizontally otherwise; on the right edge,
mirror rows so their edge side is on the right.

A small layout using the retained sidebar and tab mods:

```json
{ "id": "root", "type": "row", "divider": { "width": 1, "color": "border" },
  "children": [
    { "id": "sidebar", "type": "column", "size": { "px": 240 }, "min": 40, "max": 480,
      "divider": { "width": 1, "color": "border" },
      "children": [
        { "id": "spaces", "type": "block", "content": { "mod": "spaces" } },
        { "id": "agents", "type": "block", "content": { "mod": "agents" } } ] },
    { "id": "work", "type": "column",
      "children": [
        { "id": "tabs", "type": "block", "size": { "px": 30 }, "content": { "mod": "tabs" } },
        { "id": "main", "type": "block", "content": { "tab": "active",
          "pane": { "gap": 6, "radius": 6, "border": { "width": 1, "color": "border" },
                    "focus": { "width": 1, "color": "accent" } } } } ] } ] }
```

Sidebar on the right: swap the two children of `root`. No sidebar: set
`"hidden": true` on `sidebar` (the user can toggle it: `ctrl-shift-b`).
Narrower than 160px, the sidebar mods draw a compact rail; folding resizes
`sidebar` to 44, or 54 for a sidebar with pages (76 on macOS, room for the
traffic lights). On macOS,
the tabs also leave room for the window buttons when the sidebar is narrower.

### Layouts and mods other people made

People share layouts at herdr.dev/layouts and mods at herdr.dev/mods. Each
is a folder laid out like this home: a layout has `layouts/<name>.json` and
the `mods/<name>/` it needs; a mod is a piece for the person's own window,
so it has only `mods/<name>/` and maybe a `keys.json` with the keys it
expects. Both have a `RECIPE.md` (the brief to build it from scratch) and a
`preview.png`. The files are one build of the recipe. Asked to add one
(`herdr.dev/layouts/<owner>/<name>`, `herdr.dev/mods/<owner>/<name>`, or a
folder on GitHub):

1. Read the recipe and every file before writing anything. Before adding,
   tell the person if a mod reaches the network, runs programs (`exec`,
   `hc`) or reads files outside its own folder.
2. Copy the layout file to `layouts/` and each mod folder to `mods/`. Leave
   the recipe and preview out. Never overwrite: if a name is taken (yours
   or egregore's), rename the new one: its file or folder, the `mod` names in
   the layout, and the mod's own `mods/<name>/` paths.
3. Fit it to this setup only where its assumptions don't hold (a missing
   program, a name clash) or the person asks. If the files don't work on
   this version, or the person wants it different, build it from the
   recipe instead.
4. A mod's `keys.json`: merge it into the person's. Add its sections and
   keys, and ask before replacing a key they already use.
5. `egregore-ui check` each mod; for a layout, then `layout.switch {name}`.
   The person's own layout stays as it was; `ctrl-shift-l` switches back,
   and deleting the files removes it.

To share one: put that folder in a public GitHub repo (one folder each if
there are several), write its `RECIPE.md`, save a screenshot of it as
`preview.png` and add the repo topic `herdr-layout` for a layout or
`herdr-mod` for a mod. It shows up at herdr.dev/layouts or herdr.dev/mods
within the hour.

A `RECIPE.md` is a brief: another agent with an empty folder builds the
layout or mod from it. Write it from the real files, in this order:

1. `# Name`, one paragraph of what the person sees, `![Name](preview.png)`.
2. **What you see:** the regions top to bottom or left to right, their
   sizes, colors and type; what each one shows.
3. **How it behaves:** every agent status (working, blocked, done, idle)
   and how it looks; what clicks, keys and hovers do; what moves.
4. **Built from:** the layout's node tree and blocks, each mod and its
   `props` roles, the shipped mods it uses, the `herdr` functions and
   commands it calls, any programs it runs, its art.
5. **Watch out:** what tripped the build up and what a fresh build would
   get wrong; limits (sizes, counts); controls that do nothing yet; what
   it assumes about the setup.
6. **Done when:** checks that prove a build works, each one something the
   build really does.

The person and what they see come first; code only in Built from and
Watch out. Exact over vague (`#ab7748`, 29px, `agent.focus`), and nothing
the build doesn't do.

## Keys: `keys.json`

On upgrade, an untouched keys file from an earlier release gets the current
shortcuts. Any edit, even whitespace, keeps the entire file as yours; new default
shortcuts must then be added by hand.

```json
{
  "global":   { "ctrl-shift-t": "tab.new", "ctrl-shift-o": "pane.split:right", "alt-1": "space.select:1" },
  "terminal": { "ctrl-shift-c": "terminal.copy", "ctrl-left": "send:\u001bb", "ctrl-1": "terminal" },
  "layout:terminals": { "ctrl-shift-pagedown": "space.next", "ctrl-shift-pageup": "space.prev" },
  "mod:editor": { "ctrl-s": "editor.save" }
}
```

- Sections: `global`, `layout:<name>` (while `layouts/<name>.json` shows),
  `terminal` (a terminal has focus), `mod:<name>`. The more specific section
  wins: `layout:terminals` over `global`, `terminal` over both.
- An action is a command (`name`, or `name:value`: the value fills the
  command's first argument), `send:<text>` (types into the terminal),
  `<mod>.<command>` (delivered to that mod's `nextCommand()`), or `terminal`
  (the program gets the key).
- Named, typed command arguments use an object instead of a string:
  `"ctrl-shift-r": {"command": "layout.resize", "args": {"id": "sidebar", "px": 240}}`.
  `command` names an app command; `args` is an object (optional, defaults to `{}`).
  It can pass several arguments, numbers, booleans, arrays or nested objects.
  String actions keep their literal first-argument shorthand, including numeric
  indexes. `agent.select:2` selects the second agent in navigation order.
  `space.new:{work}` names a space `{work}`, and `space.new:{}` names it `{}`.
  Invalid binding objects or rejected arguments show an error toast when pressed;
  the key does not go to the terminal program.
- Plain ctrl+letters go to the program unless bound. Programs rely on
  ctrl+c, ctrl+d, ctrl+l, ctrl+r, ctrl+w, ctrl+a, ctrl+e, ctrl+u, ctrl+k,
  ctrl+z and ctrl+[ (Escape); ctrl+alt is AltGr on Windows; option+digits
  and letters type characters on many Mac keyboards (`[`, `@`). Don't pick
  these on your own. If the person asks for one, bind it and tell them what
  it takes from typing.
- Windows AltGr and dead-key compositions type text in terminals. macOS
  dead keys compose accents through native text input; Option keeps its
  keyboard-layout characters rather than acting as Alt.
- On macOS, shifted punctuation shortcuts accept both spellings from the
  current layout: `cmd-shift-]` and `cmd-}` match the same US-layout keypress.
  Existing `keys.json` files don't need to change.
- The macOS menu bar runs the same commands and shows the key that keys.json
  binds to each (string actions only). Rebinding updates the menus live.
- Terminal keys honor the program's negotiated Kitty mode, including on Windows.
- Windows terminal Escape stays separate from the following key.
- Search: `ctrl-shift-f` (Cmd-F on macOS) opens a find bar inside the focused terminal;
  Enter/Shift-Enter moves through matches and Escape closes it while the find field
  has focus. Clicking the terminal puts typing, including Escape, back in the program;
  the bar and its matches stay.
  Each terminal keeps its own query, and reopening selects it so typing replaces it. Search covers the screen and scrollback without replacing text selection.

## Commands

The one way to change anything; keys, mods (`run(name, args)`), menus and
you use the same list. `egregore-ui commands` prints every one with its arguments
(which are required) and what it does. Unknown argument names are errors and list
valid names; they never fall back to the current target. For example, closing a
space uses `egregore-ui do space.close --id <id> --confirmed true`, not `--space`.
Target IDs (`id`, `pane`, `space`, `terminal`) must be strings. Other non-null
types are rejected before a current-target default applies; null means omitted.
The main ones:

- Spaces: `space.new {name?, folder?, tab?, argv?, task?, machine?, focus?}`
  (machine: another machine from `hc machine ls`; omitted: the focused space's
  machine for keys and clicks, this computer for scripts; `""`: this computer.
  The space lives there, its tabs and splits stay there, and `spaces()` gives
  each space's `machine`, null here. Without folder, its terminals start in
  the focused terminal's folder when that terminal is on the same machine,
  else in that machine's home),
  `space.close {id?, confirmed?}`, `space.rename {id?, name}` ("": egregore's name again),
  `space.move {id, index}`, `space.select {index | id}`, `space.next`, `space.prev`.
  With no `argv`, the target core chooses that machine's default shell (PowerShell 7 when available on Windows).
- Pages: `page.open {name, mod?, props?, title?}` shows the page a mod adds (`page` in its mod.json),
  the one of `mod` when two share a name. A page fills the window's surface in place of
  the shown tab. It belongs to no space and has no tab, and it cannot be closed or split:
  selecting a tab, a space, or another page leaves it. `pages()` marks the shown one with `shown`.
  `props` go to the mod, and `title` names the pane (default: the page's name).
  An open page takes both when its props differ, and keeps what it shows without
  `props`. `page.open {name: "Issue", title: "#12", props: {item}}`
  shows one issue, where `item` is an `id` from `work()`.
  Answers `{tab, pane}`.
- Tabs: `tab.new {name?, space?, folder?, argv?, task?, focus?}` (argv: an
  agent to run, task: its first message). Agents run in your interactive
  shell (including fish), which stays open after the agent exits. A terminal
  that exits with a nonzero code within two seconds of launch shows an error
  toast with its exit code and last output lines. Or `tab.new {name?, space?, mod,
  props?, focus?}` for a tab whose only pane is a mod (a file, a board; split a shell
  in beside it like any tab), `tab.close {id?}` (a space stays when its last tab
  closes, and only `space.close` removes it),
  `tab.rename {id?, name}` ("": its number again), `tab.move {id?, index | by}` (by: places left (-) or right (+), skipping settled tabs as `tab.next` does, wrapping),
  `tab.select {index | id}`, `tab.next`, `tab.prev`,
  `tab.settle {id?}`, `tab.unsettle {id?}` (index, next and prev
  skip settled tabs).
- Each start of the window shows the page called Home. The restored tabs stay
  behind it. Without a page of that name, the window shows its last tab.
- egregore's daemon: `daemon.start {argv, folder}` runs `argv` in `folder`, in a terminal that no pane shows, and
  returns `{terminal}`. While a daemon runs, it returns that daemon's terminal and starts nothing. A bare `egregore`
  calls it. The Daemon page (`page.open {"name": "Daemon"}`) draws that terminal, which prints the daemon's log.
- New spaces and tabs are shown at once. `focus: false` on `space.new`
  or `tab.new` keeps the shown space and the target space's selected tab (with no
  space shown, the new space is shown), for work the person looks at later;
  such tabs go last in their space, in the order made. `focus` is a boolean.
- Panes: `pane.split {direction: "right" | "down", pane?, argv? | mod?, props?}` (a new
  terminal, or a mod pane), `pane.close {pane?}`,
  `pane.zoom {pane?}`, `pane.focus {pane | terminal, select?}`, `pane.go {direction}`,
  `pane.swap {pane?, direction | target}`, `pane.rename {pane?, name}` ("": unnamed
  again; `panes()[i].name`, kept with its tab), `pane.resize {direction, pane?, px?}` (moves
  the nearest border along that axis by px, default 40, as a drag would; a keyboard
  resize mode is a mod that runs it on h/j/k/l).
  `pane.zoom` also makes the pane its tab's focused one (the tab isn't
  selected); on the zoomed pane it unzooms and focus stays. A tab with one
  pane doesn't zoom, and a zoom ends when its tab is back to one pane.
  `pane.go` prefers the most recently focused pane along the nearest edge in that
  direction; unvisited panes fall back to overlap, then top/left layout order.
  `pane.go` also reaches visible mods whose `mod.json` or block props say
  `"focusable": true`, and starts from that mod while it holds the keyboard.
  `pane.swap {direction}` uses geometry only. Focus history lasts until the window closes.
  `pane.swap {target}` trades the places of `pane` (default: the focused one) and
  `target`, another pane of the same tab; give `direction` or `target`, not both.
  A swap moves panes, not focus: the focused pane stays focused in its new place.
  `pane.focus {terminal}` prefers the first visible layout terminal block showing that
  address, then its model pane. Clicking a terminal block focuses it too.
  With `select: false`, `pane.focus` only makes the model pane the focused one of its tab: the shown space
  and tab stay. The keyboard stays too, unless that tab is the shown one.
  While a layout terminal block is focused, implicit split/close/zoom/go/swap and
  `terminal.show` fail, as do `terminal.open`/`terminal.keep` with place right/down and no `beside`.
  They never act on the terminal's source pane. An explicit `pane` still targets that
  model pane; composition edits belong to the mod (edit its layout instead).
  Closing panes, tabs or spaces ends the terminals in them. Core ends dependent
  children and keeps children started with `--outlive-parent` running.
  On cores older than 0.1.13, egregore ends hidden children too, stopping at
  children with a pane or `herdr.space` label.
- Terminals: `terminal.open {argv?, folder?, place?, name?}` (`folder` sets the
  starting directory for tabs and right/down splits, with or without `argv`),
  `terminal.kill {terminal}` (ends the sub-agent tree, stopping at children with a
  pane or `herdr.space` label; core still applies parent-lifetime rules),
  `terminal.keep {terminal, place?, beside?}` (`beside`: right of or below the pane showing that
  terminal, without showing its tab), `terminal.park {terminal}`,
  `terminal.peek {terminal}` (peek over the tab, with keep-as-tab and close),
  `terminal.show {terminal?, pane?}`, `terminal.search` (screen and scrollback;
  find bar state stays with that terminal), `terminal.select_all {terminal?}` (selects the whole
  screen and scrollback for copying; only the alternate screen in vim and similar apps;
  Cmd+A on macOS, no default on Linux/Windows), `terminal.copy`, `terminal.paste` (copied
  files, such as Finder's or a clipboard manager's image, as if dropped; an image
  alone as `terminal.paste_image` pastes it), `terminal.paste_image` (Ctrl+V: an
  image, into a terminal on another machine: copied there, its path pasted; on
  Windows, clipboard text is pasted; otherwise Ctrl+V goes to the program, which
  reads the clipboard itself). TIFF and BMP clipboard
  images are converted to PNG before sending,
  `terminal.send_key {keys, terminal?}` (one key in keys.json syntax, defaulting to
  the focused terminal; requires an attached view and uses the terminal's current
  keyboard mode and typing connection),
  `terminal.right_click {to: "program" | "menu", terminal?}` (where right-clicks go
  when the program takes the mouse; kept as its label `herdr.right-click=program`;
  Shift+right-click is always egregore's menu),
  `terminal.scroll {lines | pages | to: "top" | "bottom", terminal?}` (moves egregore's view of the
  history, not the program: negative lines or pages go up, toward history; pages may be
  fractional, one page is the terminal's rows; on the alternate screen, such as vim or less,
  there is no history, so nothing moves),
  `terminal.select {terminal?, at?: {row, col} | "cursor", to?: {row, col}, mode?: "cell" | "word" | "line"}`
  replaces the selection, starting at the program's cursor by default.
  With `to`, the view follows the exact moving end. Line mode with `to` covers whole screen
  rows, including blank and soft-wrapped rows. Without `to`, word and line still act like
  double and triple click.
  `terminal.adjust_selection {terminal?, direction}` (left, right, up, down, page_up, page_down,
  home, end, line_start, line_end; moves the selection's end and follows it in the view;
  fails with no selection), `terminal.clear_selection {terminal?}`.
  These default to the focused terminal, like scroll, and add no default keys or copy mode.
  `terminal.copy` copies the focused terminal's selection. `terminals()` and `focused()` expose
  `selection: {start: {row, col}, end: {row, col}} | null` when the selection changes.
  Start at the cursor with `terminal.select`; use `selection.end` as a copy-mode cursor.
  Cells are zero-based; rows count from the oldest retained history through the active screen,
  so output doesn't move an existing position unless history is pruned or reflowed.
  Selection endpoints are inclusive: start is the anchor, end is the moving end, even when reversed.
  Selection is null when absent or when no terminal view is attached.
  `terminal.pin {terminal, pinned}` (pins an agent to the top of the agent lists;
  kept on the terminal as `herdr.pinned`, so every Herdr client shows it, and
  gone when the terminal ends; read it as `agents()` `pinned`). Copy, paste, paste-image and implicit
  right-click targeting follow keyboard focus, including peek and floating terminals;
  with no terminal holding keyboard focus, they use the focused pane or block.
  Dragging a text selection past the terminal's top or bottom scrolls while held;
  releasing stops it. Programs that track the mouse still get their mouse events
  (hold Shift to select text instead). A drag stays with the terminal where it
  started, including its release outside the pane; other panes don't receive it.
  Shift+click with a selection moves its end to the clicked cell, keeping its start.
  Terminals display Kitty graphics, including Unicode placeholder images used by
  programs such as yazi; partial images and scrolling follow the placeholder cells.
- Agents: `agent.next`, `agent.prev`, `agent.select {index}`, `agent.focus {terminal}`.
- Layout: `layout.switch {name?}`, `layout.toggle {id}`, `layout.show {id}`, `layout.hide {id}`,
  `layout.resize {id, px | weight}`, `layout.select {stack, child}`, `layout.set {layout}`
  (personal tree edits; on shipped layouts only click/look fields change),
  `layout.reset {name?}` (reset a shipped layout and its clicks),
  `layout.clone {name, as?}` (duplicate, then switch; default `<name>-copy`).
- App: `mod.clone {name, as?}` (duplicate; default `<name>-copy`), `mod.open {name}` (again: closes it), `overlay.close {id?}`, `app.help` (again: closes it), `app.palette` (search: pages, issues, spaces, agents and commands; again: closes it), `app.settings {section?}`, `app.config {space?}` (the Config page, at the project of a space, or at this computer's config without one)
  (sections: `look`, `machines`, `alerts`, and `keyboard` on macOS; Machines lists, updates, renames and removes ssh machines; settings edit the same files you do).
  `app.welcome`, `app.reset`,
  `app.theme {name}`, `app.zoom_in`, `app.zoom_out`, `app.zoom_reset`,
  `app.restart` (save layout documents and restart;
  terminals keep running, but egregore's daemon stops).
  Add machine lists all named ssh-config hosts in a scrollable list. Machines
  that need a password, a new host key or herdr-core installed show what to run
  in your own terminal; the picker updates once it is added. Other machines are
  added quietly. Update remote cores older than 0.1.13 from Settings → Machines so children started there end with their parent by default.
  If a Linux server reports that programs stop at logout, its
  added card warns that agents stop when you disconnect and offers the administrator's
  `sudo loginctl enable-linger -- <user>` command with Copy. A warning mark in
  Settings > Machines and the sidebar opens that card; it clears automatically
  after the administrator enables lingering. Older cores show no warning.
  Login guidance includes Copy. A machine that needs a login shows
  `hc machine login <name>` with Copy in Settings > Machines, its sidebar group,
  the welcome screen and the failed New space toast. If a remote machine was rebuilt
  or replaced and a different core answers there, its sidebar offers Connect:
  explicitly forget the old identity and pair again with the same name and target.
  Other unreachable machines don't offer this.
- Window: `window.minimize`, `window.maximize` (or back), `window.close` (quits egregore and stops its daemon).
- macOS: `app.quit`, `app.hide`, `app.hide_others`, `app.show_all`.

When the user runs a command without a required name (a key, a click), egregore
asks them. **You never get a dialog**: pass every required argument, or the
command says what's missing.

From a shell:

```sh
egregore-ui do tab.new --name "fix login" --argv '["claude"]' --task "look at the login bug"
egregore-ui do pane.split:right
egregore-ui ls          # spaces, their tabs and terminals (sub-agents under their parent)
egregore-ui status      # what's on screen: layout, focus, overlays, zoom, errors from files and mods
egregore-ui commands    # every command and its arguments
```

`egregore-ui do` prints what the command made (`{ "space", "tab",
"terminal" }`, `{ "pane", "terminal" }`) or `{ "error": "..." }` and exits 1.

## The person: `settings.json`

What's about the user, never a look:

```json
{ "zoom": 1, "sounds": { "enabled": true } }
```

- `layouts` holds choices made in Settings > Look, under
  `layouts.<layout name>.<option key>`. A chosen value is saved even if it
  equals the declared default. Unknown keys and outdated values stay in
  the file. Missing or invalid choices use the layout’s declared defaults.
  Updating, resetting or re-syncing the layout keeps these settings.
- `zoom` scales the whole app: terminals, mods, the layout's px sizes
  (0.5 to 3; the zoom keys change it). Write sizes as designed at zoom 1.
- `sounds`: `{ "enabled": true, "done": "<file>", "blocked": "<file>" }`.
  When an agent needs the person, or finishes while they aren't looking at
  it, egregore plays a sound and (unless they're looking) posts a toast that
  goes there when clicked. `done` / `blocked` replace the bundled MP3s
  (path absolute or relative to `~/.config/egregore-ui`). Changes apply live,
  including the Play buttons in Settings > Alerts.
- `core`: the herdr-core binary to use, when it isn't where egregore looks
  (PATH, the login shell's PATH, `~/.local/bin`, Homebrew, mise, Nix,
  cargo). Read at start.
- `wsl`: Windows only. Choose the distro for **This computer** in Settings → Machines,
  then Restart (or run `app.restart`). The app and `appHome()` stay on Windows.
  Setup can install `hc` in the distro or continue without WSL. egregore keeps the
  distro running after the window closes and releases it when you switch environments.
- `worktrees`: `{ "directory": "~/Developer/worktrees" }` sets where the shipped
  New worktree dialog creates checkouts: `<directory>/<repo>/<branch>` (branch
  slashes become dashes). Default: `~/.herdr/worktrees`. Use an absolute path or
  `~` / `~/...`; Windows paths work too. The setting lives in this app's
  settings.json; the path and `~` refer to the space's machine, including remote
  spaces. Read when New worktree opens; existing checkouts are not moved, and
  Open / Remove worktree still use Git's checkout list. No mod clones needed.
  The app does not read the TUI's config.toml; set its `[worktrees] directory`
  to the same place if both should create checkouts together.
- `terminal_line_height` (default 1, 0.8..2), `terminal_cell_width`
  (default 1, 0.8..2) and `terminal_scroll_speed` (default 1, 0.1..5):
  terminal row height, column width and wheel/trackpad speed, used where the
  layout leaves them unset.
- `font`, `font_size`, `font_weight`, `font_weight_bold`, `ui_font`: used where
  the layout doesn't set its own. egregore (main) leaves these unset. Bigger panels: `zoom`.
- `font_ligatures`: programming ligatures are off by default; set `true` to
  enable them in terminal fonts such as JetBrains Mono and Fira Code. The cursor
  and background changes (including selections) break ligatures so individual cells stay clear.
- `terminal_rtl` reorders right-to-left text in terminal panes. Off by default.
  Programs that already reorder RTL text, such as terminal Emacs, will show it
  reversed. RTL columns separated by spaces can swap, and some Arabic letters
  may stay disconnected.
- `theme`: a theme name or `{light, dark}`; used where the layout sets none.
  The theme picker overrides any layout and stays on that layout.
- `colors`: theme color overrides (`{"accent":"#ff8800"}`), with the same
  precedence as fonts.
- `appearance`: `"light"` or `"dark"` always; absent, the system's. A layout
  with a light and a dark theme shows the matching one.
- `option_as_alt`: macOS only, `"auto"` (default), `"on"`, `"off"`, `"left"`, or `"right"`.
  Available in Settings → Keyboard.
  `"auto"` sends Option as Alt on US, US International, ABC and ABC-India;
  other layouts keep native Option text and dead keys. `"on"` enables terminal
  Alt shortcuts (including Option+E without composition); `"off"` keeps native
  Option input on every layout. `"left"` / `"right"` makes only that Option
  key act as Alt; the other types characters. Changes apply immediately, including layout
  switches. Linux and Windows are unchanged.
- `minimum_contrast`: terminal text contrast ratio, `1` (default) leaves
  program colors unchanged. Set it to `1.6` to enable the previous readability
  adjustment, or another number from `1` to `21`. Text below that ratio is
  replaced with near-white or near-black, whichever contrasts more with its
  background; this is a threshold, not a guaranteed resulting ratio.
  Box/block, Powerline and sprite glyph colors are never adjusted.
  Changes apply immediately, including text already on screen.
- `clipboard_write`: `false` blocks terminal programs from writing the local
  clipboard (default `true`, including remote terminals attached in this window).
  OSC 52 accepts base64 UTF-8 text up to 1 MiB: `c` writes the system clipboard,
  `p` writes Linux primary selection. `s` is ignored; cut buffers `0`–`7`
  are treated as the system clipboard.
  Clipboard reads (`?`) are never allowed.
- `copy_on_select`: copy a mouse selection to the clipboard on release (default
  `true`). Set `false` to leave the clipboard untouched while keeping the selection
  visible; `terminal.copy` (Cmd+C/Ctrl+Shift+C) still copies it. Where Linux
  supports PRIMARY, terminal selections set it independently of this setting
  and middle-click pastes it. On Wayland without PRIMARY support, middle-click
  pastes clipboard text. Middle-click pastes the clipboard on Windows and does
  nothing on macOS. Programs that capture the mouse still receive middle-clicks.
  Hold Shift while dragging in programs that capture the mouse.
- `pane_scrollbars`: `false` hides the scroll position thumb at a terminal
  pane's right edge (default `true`). It shows only when the pane has
  scrollback — never on the alternate screen (editors, pagers) — and
  drags to move through it.

## Programs: `programs.json`

Every pane, agent and terminal carries `program`: its name, icon and tile,
from one table, so every mod shows the same, and the app's own toasts
("Kiro finished") use the same names. An agent's own report wins;
else the program the terminal runs (an interpreter shows what it runs:
`node .../vite` is Vite, `npx vitest` is Vitest); shells are `shell`,
anything unlisted is `program` with a color of its own. The built-in table
has 124 programs (agents, editors, runtimes, tools, databases, infra);
`programs.json` here adds to it or changes entries field by field:

```json
{ "programs": {
    "lazygit": { "name": "Git", "tile": "#f05032" },
    "mytool": { "name": "My Tool", "icon": "my-icons/mytool.svg", "tint": true,
                "tile": "#334155", "color": "#ffffff", "match": ["mytool-dev"] } },
  "shells": ["xonsh"], "interpreters": ["pipx"] }
```

- `icon`: a path in the home folder. `tint: true` for a one-color glyph
  (drawn in `color` on a tile, or the text color), false for a picture.
- `match`: other process names (or agents' `app` names) for the entry.
- `run`: how to start it (`["agent"]` for Cursor), for agents people start
  from a menu: `knownAgents()` lists the entries with one, and whether this
  machine (or another) has them installed. For example, override
  `"claude": { "run": ["my-claude"] }` or add
  `"claude-alt": { "name": "Claude (alt)", "icon": "icons/claude.svg", "run": ["my-claude-alt"] }`
  inside `programs`. Use programs or shell functions, not aliases (the launcher
  does not expand them). On macOS both checks and the menu launcher load login profiles before
  running the agent and leaves an interactive login shell when it ends.
  Codex starts as `codex --no-daemon`: a shared Codex daemon would make later
  sessions use the first terminal's identity and stop with it.
  An explicit key still wins over another entry's `match`, so a personal
  `"python3": { "name": "…" }` keeps its name; only the generic `agent`
  fallback yields to a `match` (Cursor's process is `agent`).
  On remote Unix machines, both the installed-agent check and launcher load
  that user's login/interactive shell for sh, bash, zsh, dash, ksh and fish, so
  its PATH includes shell-configured tools. Other shells keep the sh launcher.
  Local Linux launches keep interactive non-login shells. Local and remote checks
  include functions in bash and zsh; fish checks find executables only. Installation
  checks are cached for up to a minute; changing the commands checks again.
  Invalid JSON is reported in `programs.error` (a valid file has no error).
- It follows what runs in the terminal now (lazygit, nvim), else what it
  started with.

## Text: `messages.ftl`

The window's text is in the [Fluent](https://projectfluent.org/fluent/guide/) format, and each message has an ID. To
change one, find its ID in `locales/en-US/` and give the ID a new text in `messages.ftl`:

```ftl
config-template-snag = Papercut
```

- A `{ $name }` in a message is a value that the window fills in. Keep it, or the message loses that value.
- An ID that the window does not have, or a file that does not parse, is reported in `messages.error`. The window then
  shows the shipped text.
- So far the Placeholders, Prompts, and Templates pages of Config have their text here. The other text is still in the
  code of each mod.

## Mods: `mods/<name>/`

```
~/.config/egregore-ui/mods/<name>/
  main.js       the mod's view, if it has one
  link.js       the terminal link handler, if it has one
  mod.json      where it first appears: { "place": "right" | "left" | "top" | "bottom" | "none", "size": 320 }
  dashboards/   dashboards for the Metrics page, if it has any
  *.js, *.svg   more modules ("./ui.js"), its own icons
```

- `"api_version": 1` in `mod.json` names the version of the mod API that the mod
  needs. Set it in every new mod (see Versions of the mod API).

- `"focusable": true` in `mod.json` lets `pane.go` give a shown copy the keyboard,
  and in a block's `props` that block's copy alone. It gets `"focus"` from `nextCommand()`: focus your own handle then
  (`this.handle.focus()`) and handle keys with `on_key_down`. The copy gets `"focus"`
  again after a popup over it closes. Leave with `run("pane.go", {direction})`.
  Without this opt-in, navigation and clicks stay unchanged.

- `"page"` in `mod.json` adds a page to the sidebar:
  `"page": { "name": "Inbox", "icon": "mods/inbox/inbox.svg", "order": 20, "count": true }`.
  `name` and `icon` (an svg path) are needed, and so is `main.js`. Pages sort
  by `order` (default 100), then name. egregore keeps 10 for Home, 20 for
  Inbox, 25 for Daemon, 30 for Archons, 40 for Metrics and 50 for Config. Removing the folder
  removes the page. Selecting it runs `page.open {name}`, which shows the mod
  as the page of the window. A page of your own replaces egregore's page of the same `name` there. With `"count": true`, egregore also runs a second copy of the mod
  for as long as the window is open, drawn at no size with
  `props().part === "count"`: call `setPageCount(n)` there with how much waits
  for the person. The sidebar shows a count over 0, and the banner's red band
  shows while any page has one. With `"sidebar": "unlisted"` (default `"listed"`),
  the sidebar and the search leave the page out and only `page.open` shows it: for
  a page that needs props. A broken `page` adds no page and shows in
  `egregore-ui status`.

- `dashboards/<file>.json` in a mod adds a dashboard to the Metrics page. The mod needs no `main.js` for it:

  ```json
  {
    "name": "Reviews",
    "order": 40,
    "charts": [
      { "title": "Reviews per day", "type": "columns", "wide": true,
        "query": { "table": "reviews", "measure": "reviews", "by": "day", "split": "result" } },
      { "title": "Sessions per harness", "type": "bars",
        "query": "select harness, sum(sessions) as sessions\nfrom sessions\nwhere day >= :since\ngroup by harness" }
    ]
  }
  ```

  `order` sorts the dashboards (default 100). egregore's Usage, Issues and Skills have 10, 20 and 30. `type` is
  `bars`, `columns`, `line`, `grid`, `number` or `table`. `"wide": true` gives a chart the full width. `query` is SQL
  for `queryMetrics`, or the choices of the page's menus. SQL returns a name, then an optional split, then a number. A
  `number` chart needs only the number, and a `table` draws any columns. For the choices, an unknown `table`,
  `measure`, `by` or `split` shows an error that lists the known ones. When the person changes the dashboard, the page
  writes a copy to `dashboards/<mod>/<file>.json` and shows it in place of the mod's. Deleting the copy, or **Restore
  the original** on the page, brings the mod's back.

- `Terminal` of the `egregore` module draws a live terminal inside a mod's view:
  `Terminal.new("session", { terminal: address })`, as large as its parent. A click
  gives it the keyboard. The id must be unique in the mod's whole view.

- `SnapScroll` of the `egregore` module shows one child at a time, as large as
  its parent, and slides between them with the wheel, a touchpad, or your code:

  ```js
  SnapScroll.new("cards", { items: cards.map(({ id }) => id) })
    .children(cards.map((card) => this.card(card)))
  ```

  - `items` names the children in order, with one key for each. The area stays on
    the same key when the list changes.
  - `snapBy("cards", 1)` and `snapBy("cards", -1)` slide one item on or back.
    `snapTo("cards", id, "smooth")` slides to an item, and `"instant"` shows it
    at once.
  - `snapPosition("cards")` returns `{ at, to, moving }`. Check `moving` before a
    press or a key acts on an item, because that item may be on its way out.
  - Each child gets the size of the area. Put longer content in an
    `overflow_y_scrollbar()` area, and stop the wheel from reaching the
    `SnapScroll` with `on_scroll_wheel` and `cx.stop_propagation()` on an element
    around it, until the content is at its end. The `inbox` mod does this.
  - Pass an empty `div()` for a child that is not between `at` and `to`, and not
    next to them.
  - The id must be unique in the mod's whole view. With reduced motion, the area
    changes items without a slide.

- `"palette"` in `mod.json` adds entries each time the command palette opens.
  For example, `"palette": [{ "title": "TUI sessions", "command": "mod.open", "args": { "name": "tui-sessions" }, "words": "agents" }]`.
  Use an app command with its required arguments in `args`, or this mod's own
  `<mod>.<command>` with no arguments. A mod command needs a shown copy listening
  with `nextCommand()`. Use `mod.open {name}` to open a mod as an overlay, or
  `tab.new {mod, props}` to open one with props. `group` defaults to "Mod"
  ("Recent" is reserved). `words` is an optional string of search terms.
  Malformed entries and duplicate command and argument pairs are skipped.

- The first time egregore sees a folder, it docks one copy per `mod.json` into
  the shown layout (`"none"`: only where a layout or another mod puts it).
  After that, the layouts decide. Saving any file reloads every copy in place
  (not files the app writes: `jsconfig.json`, `.d.ts`, hidden ones,
  `node_modules`). The old build's tasks and timers stop: a loop ends at its
  next `cx` use. A broken save keeps the old version running and shows in
  `egregore-ui status`; its top-level code has already run, so keep side effects
  on `globalThis` out of the module's top level.
- A copy starts the first time it shows, then stays alive while its block is in
  the layout, shown or not (a hidden column, the other child of a stack, a pane
  in another tab or behind a zoom): switching back finds it as it was. Its
  timers keep running while hidden, so poll gently. Another layout starts its
  mods fresh (pane mods belong to their tab and stay); a block removed or given
  another mod or props starts over. `<mod>.<command>` reaches shown copies only.
- Images and SVGs are referenced from `~/.config/egregore-ui`:
  `image("mods/<name>/logo.svg")` (full color), `svg("mods/<name>/icon.svg")`
  (tinted with the text color). Saving an asset under `mods/` updates every
  mod showing it, including images that were missing or invalid on first load.
- Read the default layout's `sheet-side`, `sheet-tabs` and `sheet-pane`
  as examples of sidebar, tab and pane header mods.
  The shipped `spaces`, `agents`, `tabs`, `pane`, `workspace-chrome`,
  and `workspace-status` are available for personal layouts. Other examples
  include `menu`, `prompt`, `confirm`, `help`, `toast`, Terminals'
  `picker`, `peek`, and `worktree` (git worktrees as spaces: the space menu's and the + menu's New worktree,
  Open worktree (the repo's checkouts, filtered; one already shown is gone
  to) and Remove worktree open it as a dialog with props `{space, folder?,
  action: "new" | "open" | "remove"}` (the repo: folder, else where the
  space's first terminal is), or with `{branch, tab?, argv?}` to make one at once with
  that first tab; checkouts go to
  `<worktrees.directory>/<repo>/<branch>` on the space's machine (default
  `~/.herdr/worktrees`; see settings.json above); the
  default sidebar nests worktree spaces under their repo's and shows each
  space's repo, branch, ahead/behind and uncommitted changes). Shipped mods
  are egregore's; duplicate with `mod.clone` before editing.

### Versions of the mod API

The mod API has one version, a whole number, which covers `herdr`, `egregore`
and `gpui-kit`. `apiVersion()` from `"egregore"` returns it. It goes up only when a change
can break a mod, not when egregore adds or deprecates a function.

- The window supports one version at a time. It does not load a mod whose
  `api_version` is another one. The mod's place and `egregore-ui status` say
  which version the mod needs and which one the window supports, and every other
  mod runs. A mod that is already running keeps its old code, as after any
  broken save, until the window restarts its mods because their memory is
  nearly used up.
- A mod without `api_version` loads without this check, and fails only where
  it calls something that is gone.
- `@deprecated` in a `.d.ts` file marks a function that goes away, and says
  what to use instead. The function works until the next version.
  `egregore-ui check` names each one that a mod uses.
- `mod-api-changelog.md` beside this file says what to change for each version.
  Change the mod, then its `api_version`.

### Terminal link handlers

In `mod.json`, declare what the mod can open:

```json
{"place":"none","link_handlers":[{"kind":"file","pattern":"(?i)\\.png$"}]}
```

egregore offers the same URLs and paths it detects for native clicks, including
recognized paths that are missing or remote. Rules use Rust regex search.
File rules match decoded `file:` paths, and URL rules match the full URI.
Each mod gets the link kind from its first matching rule. Plain paths use the
native diagnostic suffix fallback. Bare filenames and backslash paths are skipped.
The first time a mod has link rules on a personal layout, egregore adds it to
that layout. Edit `link_handlers` to reorder or remove it.

Export `handleLink(click)` from `link.js` (it can be async). It receives
`{link, source}` and can import the usual functions from `"herdr"` and `"egregore"`. The source
names the clicked terminal and its machine, cwd, pane, tab and space.
`link.raw` keeps the original text or the OSC 8 destination. `link.path` is
null for remote, unresolved or non-UTF-8 paths. Plain paths can carry a
`:line` or `:line:column` suffix, exposed as optional 1-based `link.line` and
`link.column`. Line ranges (`:5-12`, `#L5-L12`, `#L5-12`) and anchors (`#L5`)
set `link.line` to the first line. A column needs a valid line. egregore keeps a
verified literal filename intact and can report coordinates even when
`link.path` is null.
File URIs have no coordinates. egregore can verify their local paths when the
host is empty or `localhost`. With WSL active, verified guest files give the
handler a Linux path, even if Windows opens the file. A link handler starts
without opening a view and shares `localStorage` with views of the same mod
with null props.
Return `"handled"` when done or `"pass"` to try the next matching mod.
If all pass, a local terminal uses the usual opener target. A matched file
from a remote terminal has no opener target. A handler has 30 seconds to
answer. A load or handler error stops the click, shows a toast and appears in
`egregore-ui status`.

### Check before you finish

```sh
egregore-ui check ~/.config/egregore-ui/mods/<name>
```

Loads and renders the mod's view if it has one. It validates link rules. It
fails when the window does not support the mod's `api_version`. It prints a line for each
deprecated function that the mod's scripts import, with what to use instead, and still
passes: `main.js:3: oldName of "herdr" is deprecated. Use newName from "egregore". ...`.
It reads the text of the scripts, so it misses a name that a script builds while it runs.
For mods with link rules and standalone link mods, it verifies that `link.js`
exports `handleLink` without running the module or its imports. It exits
nonzero with the exact error. Run it after every change.

`init()` runs for real during a check. Import `checking` from `"herdr"` and
use `if (checking()) return;` before starting helpers or writing files.
`checking()` is true throughout a check and false in a live window.
`exec`, `hc` and `writeTextFile` still run during checks and warn when called.

### A mod

```js
import { View, div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { exec, spaces, theme, run } from "herdr";

export default class Branches extends View {
  init(_props, cx) {
    this.branch = {};
    cx.timer.every(3000, (cx) => this.refresh(cx));
    this.refresh(cx);
  }

  refresh(cx) {
    cx.spawn(async (cx) => {
      for (const p of spaces()) {
        // on: a space on another machine runs git there.
        const r = await exec("git", ["branch", "--show-current"], { cwd: p.folder, on: p.machine });
        this.branch[p.id] = r.stdout.trim();
      }
      cx.notify();
    });
  }

  render(cx) {
    const t = theme();
    return v_flex().size_full().bg(t.surface).p(10).gap(4).text_size(13).children(
      spaces().map((p) =>
        h_flex().id(`b-${p.id}`).gap(8).hover((s) => s.bg(t.raised))
          .on_click(() => run("space.select", { id: p.id }))
          .child(div().text_color(p.active ? t.foreground : t.muted).child(p.name))
          .child(div().text_color(t.dim).child(this.branch[p.id] ?? ""))));
  }
}
```

Rules:
- `main.js` default-exports a class extending `View`. `init(props, cx)` runs
  once; `render(cx)` describes the UI and runs again after `cx.notify()` and
  whenever egregore's live data changes (spaces, agents, terminals, focus,
  theme, shared state). Don't poll those.
- Module code runs once per source version and is shared by copies, even after all
  copies close. Keep instance state and host calls in constructor/init, not module
  scope. Each copy gets its own instance and tasks. Views with the same mod
  and props share live `localStorage` values.
- **Never keep a `cx` and use it later.** Every callback gets its own:
  `on_click((event, cx) => …)`, `cx.spawn(async (cx) => …)`,
  `cx.timer.every(ms, (cx) => …)`.
- No `setTimeout`/`setInterval` (use `cx.timer`), no top-level `await` (use
  `cx.spawn` in `init`). Anything slow goes through `exec` or `fetch`.
- Size: put `.id("root").on_size_change((size, cx) => { this.size = size; cx.notify(); })`
  on the root `div()`, `h_flex()` or `v_flex()`. It reports `{width, height}`
  in logical pixels after the first layout and whenever the size changes,
  even with the pointer elsewhere. It does not change `props()`.
- Cleanup: an optional `async close(cx)` on the exported `View` gets one final
  call when its pane, tab, layout-owned slot or overlay goes, and on app quit.
  It is not called for a hidden copy or an inactive tab. Start cleanup inside
  `close()`; don't await work started earlier. Await cleanup directly,
  for example `async close(cx) { await exec("hc", ["kill", this.browser]); }`.
  Closing stays responsive: cleanup has at most 250 ms (shared across copies
  on quit), then unfinished tasks are cancelled. On quit, use `exec(...)` and
  `run("terminal.kill", { terminal: address })`: those go out before the event
  loop stops; other commands may not run. An `exec` already started keeps
  running; don't start new long-lived work in `close`. This is best-effort,
  not a guarantee after a crash or forced termination.
- Use `theme()` colors so the mod follows the user's theme.
- **Animate natively, never with a timer.** Every redraw of a mod redraws
  the whole window, so `cx.timer.every(90, () => cx.notify())` for a
  spinner costs real battery. Use `.frames(["⠋", "⠙", …], 90)` (shows
  each string in turn as the element's text), `svg(arc).spin(900)` (turns
  an icon once every 900 ms: a ring spinner, e.g.
  `mods/workspace-chrome/spinner.svg`), or `.loop("opacity", { from:
  0.4, to: 1, period: 1200 })` (also width, height, left, top), and
  `.transition(...)` for changes: they run without your script and stop
  when not shown. Timers are for data (a clock, a fetch), and only as often
  as what they show changes. Mod timers keep running while the window is
  hidden. To pause a stream or poll, check `window()?.visible` in the timer
  and stop when it turns false. Read it in `render` and restart when true.
  `window()` is null when there is no window (`egregore-ui check`), so use `?.`.
  See `herdr.d.ts` for what each platform reports.

### UI

Chained builders with GPUI's snake_case names: `div()`, `h_flex()`,
`v_flex()`; `.size_full()`, `.flex_1()`, `.gap(n)`, `.p(n)`, `.px(n)`,
`.w(n)`, `.h(n)`, `.items_center()`, `.justify_between()`,
`.overflow_y_scrollbar()`; `.child("text")`, `.text_size(n)`, `.font_semibold()`,
`.truncate()`, `.text_color(c)`; `.bg(c)`, `.border(1)`, `.border_color(c)`,
`.rounded(n)`; `.id("unique")` then `.on_click(...)`, `.on_mouse_down("right", ...)`,
`.hover((s) => s.bg(c))`, `.on_scroll_wheel(...)`, `.on_pinch(...)`. Mouse buttons are `left`,
`right`, `middle`, `back` and `forward`; the last two are the mouse's side buttons. Keyboard: `this.h = cx.focus_handle()`
in init, `.track_focus(this.h).on_key_down((e, cx) => …)`, `this.h.focus()`.
`ScrollHandle` from `gpui-base` scrolls a plain `overflow_*_scroll()` or
`overflow_*_scrollbar()` area from code. Create `this.scroll = ScrollHandle.new()`
in `init`, attach `.track_scroll(this.scroll)`, then call
`this.scroll.scroll_to_item(index)` to reveal a zero-based direct child with
only the movement needed. Requests run once after layout; visible children stay put.
It also says where the area is, as does a virtual list's `VirtualListScrollHandle`:
`offset()` (`{x, y}`, counted up from 0 at the start), `content_size()` and
`viewport_size()` (`{width, height}`). They are in the px you write, whatever the
zoom, and are the last layout's: all zero before the first frame, kept while the
area is hidden, and a `scroll_to_*` request shows in them once it has run, not
right away. `content_size()` includes padding and is never smaller than the viewport.
The area is at the end when `offset().y + viewport_size().height >= content_size().height - 1`.
Event positions and `on_size_change` sizes are window px: divide them by
`settings().zoom` before mixing them with these. `list` and `uniform_list` take no handle.
Lazy lists: `list` and `uniform_list` come from `gpui-kit`, where `div` is;
`v_virtual_list` and `h_virtual_list` come from `gpui-base`. They need a
definite height from their container: a `flex_1()` chain with no explicit
`h(n)` anywhere lays out at zero and draws nothing. `track_scroll` works on a
plain scroll area and the virtual-list pair; `list` and `uniform_list` keep
their own position, so pair a `Scrollbar` of the same id instead.
`.on_drop((event, cx) => …)` on a plain layout element receives external files as
`event.paths` (absolute paths).
`.id("file-row").drag_paths([absolutePath], { on: machine })` makes a plain layout
element a file/folder drag source for terminals. Omit `on` (or use null)
for local paths; remote paths retain their source machine. Ordinary clicks
still work; dropping outside a terminal cancels without pasting.
A terminal on the source machine receives quoted paths without Enter.
Local files dropped onto a remote terminal are copied there like an OS file
drop; local folders and remote paths dropped onto another machine are refused.
Paths containing control characters are rejected, including clipboard files.
`.on_hover((hovered, cx) => …)` reports pointer entry and exit on buttons
and other interactive controls too.
`.on_mouse_move` and `.on_mouse_up` fire only over the element. For a drag that
should keep following the pointer once it leaves (dragging a tab off the bar),
use `.on_window_mouse_move((e, cx) => …)` and `.on_window_mouse_up("left", (e, cx) => …)`
on a plain layout element. They observe moves and matching releases in the
window, including over terminals, without affecting normal event handling.
Positions are in window pixels, with `local_position` relative to the
element's box. Track a left drag while `pressed_button === "left"`. If it
ends outside the window without a release event, cancel on the next move
that reports no left button.
`.when(cond, (el) => …)`, `.children([...])`. Controls from `gpui-base`
(`Button`, `Checkbox`, `Switch`, `InputState` + `Input`) are unstyled: style
them. Text states (`InputState`, `TextareaState`, `EditorState`) take the
keyboard with `focus()` and give it back with `blur()`. egregore then hands the
keyboard to the dialog or pane, and the field stays usable. `release()` frees
the state. Text: `TextView.markdown(id, text)` renders Markdown.
`.raw_html(false)` shows embedded HTML tags and blocks as literal text.
Markdown autolinks stay clickable. With
`.selectable(true)`, `.on_selection_change((s, cx) => …)` gets a settled
selection or `null` when it clears. `s.text` matches what copying the selected
text in that view gives you. When `s.range` is present, use
`markdown.slice(s.range.start, s.range.end)` to get the original Markdown.
`.highlight_range(start, end, color)` paints behind the text rendered from any
Markdown source range, including offsets found with `markdown.indexOf(query)`.
When `s.position` is present, place a popup with
`openOverlay({ mod: "selection-actions", kind: "popup", at: s.position })`.
`EditorState.new({
language, value, readonly, font_family: settings().font_family, syntax: {
keyword: theme().ansi5, ... } })` + `Editor.new(state)` is a code view (readonly)
or editor with syntax highlighting, line numbers and folding. For Markdown
source, set `language: "markdown"` or `"md"`. The `syntax` keys are `heading`,
`strong`, `emphasis`, `code`, `quote`, `list`, and `link` (the URL). Use
`theme()` colors for light and dark layouts. Built-in syntax colors use a
dark-editor palette. Call
`state.set_soft_wrap(wrap)` from a view callback to switch between wrapping
long lines and scrolling sideways while keeping the editor's text and selection.
Tab indents by 2 spaces. Set `tab_size` (1 to 16) for the number of spaces per
indent and the spacing of the indent guides. Set `hard_tabs: true` to insert
literal tabs. The text renderer chooses the displayed width of tab characters.
Once a file's style is known, call `state.set_tab_size(4, false)`.
A viewer opens beside the shell as a pane: `pane.split {direction, mod, props: { file }}`.
The full surface is in `gpui-kit.d.ts` next to this file.

### The `herdr` module

All of it is in `herdr.d.ts`. In short:

- Live data: `spaces()` (each with its tabs, status, name, named, folder,
  machine, kind, branch),
  `machines()` (name, null for this computer; layout:
  `loading`, `ready`, or `unavailable` on this connection; loading ends on
  the first read even if it fails, and offline machines are unavailable),
  `agents()` (status, app, space, tab, pinned, focused and `since`, which is
  null when the initial time is unknown and stays the same when looking at a
  "done" agent on any Herdr client turns it "idle"), `terminals()` (every core
  terminal),
  `focused()`, `layout()`, `theme()` (every color by
  name: background (the terminals', cards), canvas (behind cards), chrome
  (sidebars, bars), surface, popover, raised, hover, selected, border,
  input (a stronger border), foreground, muted, dim, accent,
  accent_foreground, solid and solid_foreground (a primary button),
  selection, working, blocked, done, idle, unknown, ansi0..15; light and
  dark themes name the same ones), `settings()` (with `dark`: the
  appearance now), `keys()`, `commands()` (every app
  command, its arguments and what it does), `layouts()` (the layout names).
  `focused().agent` is the agent an agent block shows.
  `focused().space`/`tab` describe the current window context. With a layout terminal
  block focused, `pane` and `shown` are null; `terminal` and `cwd` describe that block,
  not its source pane. A terminal in a window (`openOverlay` with a `layout`) that has
  the keyboard is reported the same way; pane commands without a `pane` still act on
  the focused pane under the window. Check `focused()?.pane` before offering pane controls.
  `panes()` still lists only model panes; none is focused while a terminal block is.
  `terminalRows(terminal, from, count)` reads up to 128 terminal rows with their cell
  text, widths and wraps for copy-mode motions and searches, or returns null without
  an attached view. Reading rows does not subscribe to terminal output.
  For composition navigation: `run("pane.focus", {terminal: nextAddress})`.
  Terminal copy/paste and implicit right-click routing follow the focused block.
- Floating: `placement()` (null unless this copy floats).
- Act: `run(command, args)`.
- Overlays: `openOverlay({ mod, props, kind: "dialog" | "popup" | "window", width, height, at, frame })`
  returns an id; the mod gets `props().overlay` and closes itself with
  `closeOverlay(id)`; Esc closes the top dialog or popup. `frame: "none"`
  drops egregore's border, corners and shadow so the mod draws its own.
  `at: "top"` with `offset` centers a dialog or popup that many pixels below
  the window's top. An `offset` up to 1 is a share of the window's height.
  `notify({ title, body, level, icon, timeout })` posts a notification, drawn
  by the layout-chosen mod (default: `toast`).
- Windows (`kind: "window"`): stay open until closed, over the layout and
  under dialogs; a press the mod doesn't stop drags it (stop it on your
  controls, like a title bar's buttons), it stays where dropped, and the one
  pressed last is on top. Sized by content unless `width`/`height`; at `at`
  or centered. `key: "name"` remembers its spot (opening that key again
  replaces it); `keep: true` with a key reopens it on the next start. A
  layout switch closes windows; kept ones come back with their layout.
  A window can hold a layout, terminals too: a terminal keeps its presses
  (selecting text), so give it a mod block to drag by, a title bar:
  `openOverlay({ kind: "window", key: "t7", width: 600, height: 400, layout: { type: "column", children: [{ type: "block", size: { px: 28 }, content: { mod: "my-titlebar" } }, { type: "block", content: { terminal: "t7" } }] } })`.
- Machine: `exec(cmd, args, { cwd, on, timeout })` (the user's real environment; use this,
  not `process.run`; `on: space.machine` runs there, omitted means local).
  `timeout` is milliseconds, defaults to 30,000 and is capped at 600,000 (10 minutes),
  locally and remotely. It rejects on timeout, if the program cannot start or the machine cannot be reached.
  `hc(args)` (`hc read <t>` gives a terminal's text),
  `home()`, `appHome()`, `playSound("done" | "blocked" | file)`.
  `knownAgents({ on })`: the agents people can start (programs.json's
  `run`), most picked first, each `installed` or not there (asked of the
  shell agents start in; a remote Unix machine's login/interactive shell when supported);
  rejects if the check fails (failed checks are not cached); start one with `argv: agent.run`.
  `pickFolder({ prompt })`: the system's folder picker (here only),
  resolves with the folder or null.
  `pickFiles({ prompt, multiple })`: the system's file picker (here only),
  resolves with the files' paths or null on cancel, and rejects if the picker fails
  or a path cannot be represented as a string.
- Files: `readTextFile(path, { on })` (here, or on that machine),
  `writeTextFile(path, text, expected)` (here only), and
  `watchFolder(dir)` (here only; poll a remote space's folder): resolves with the changed paths the next time anything
  under `dir` changes. In WSL, use Linux paths for guest files and watch results.
  `appHome()` stays on Windows.
  On Linux, Git-ignored directories and Git objects are skipped,
  and trees above 4096 non-ignored directories reject the watch; use a timer fallback.
  macOS and Windows watch recursively, including ignored directories.
  A returned root path means refresh everything (the pending paths are bounded).
  At most 64 folders can have pending watches at once; further folders reject.
  Idle watches can be reclaimed to make room, so reload when starting a watch.
  The returned promise also has `cancel()`: keep it and cancel when you stop
  showing the folder. Cancellation resolves with `[]` and releases this call
  without stopping other callers: `const watch = watchFolder(dir); watch.cancel();`.
  Closing a mod copy cancels its pending calls.
  `cx.spawn(async (cx) => { for (;;) { await watchFolder(dir); this.reload(); cx.notify(); } })`.
  Files and Changes coalesce watch events and poll while the window is focused.
  Polling starts at 10 seconds, and both kinds of refresh wait longer after slow Git scans.
- Window title: `setWindowTitle(title)` sets the OS window's title, which window switchers,
  taskbars and time trackers read. The last call wins; `null` restores `egregore`. Call it when the
  title changes, not on every render.
- App icon badge: `setBadge(text)` puts `text` on the app's Dock icon (macOS; other platforms
  ignore it), e.g. `setBadge(blocked ? String(blocked) : null)`. The last call wins; `null` or `""`
  clears it.
- `notify({ ..., action: { name, args } })`: the toast runs the command when clicked.
- This copy: `props()`, `shared(key)` / `setShared(key, value)` (every mod
  sees it; setting re-renders all), `nextCommand()` (key commands for this
  mod: `cx.spawn(async (cx) => { for (;;) { const c = await nextCommand(); …; cx.notify(); } })`).

Mods are trusted code: commands and network access (including `fetch`) are unrestricted.
Other built-ins: `localStorage` (shared by mod and props), `console.log`, `fetch`,
`import * as fs from "fs/promises"` (read in home, write under `~/.config/egregore-ui`).

### The `egregore` module

What egregore adds to the window is in `egregore`, not in `herdr`, and `egregore.d.ts` declares all of it. A mod
draws again when a value changes. Only `setPageCount`, `setFloatClearance`, `setDaemon`, `saveConfig`, and the
functions that change the board, an issue, or an archon write anything.

- `apiVersion()`: the version of the mod API that this window supports.
- `message(id, values)`: the text of a message from `locales/en-US/`, or the person's own from `messages.ftl`, with
  `values` filled in. Call it while drawing, so that an edit shows at once. It throws for an ID that does not exist.
- `pages()` (`{mod, name, icon, count}` for each page mods add) and `setPageCount(n)`, which sets the count of
  the mod's own page.
- `setFloatClearance({ right, bottom })` keeps that much of this copy's pane free of the frameless blocks that float on
  the window's bottom edge, such as the `undo` bar, while the pane is on screen. Give the width of what stands at the
  right and the height of what stands at the bottom, in logical px, and `null` to end it. The `inbox` mod keeps its list
  and its answer buttons free with it.
- `resolvedConfig(spaceId)`: the egregore config that applies to a space, as every setting in force by its dotted
  key, from the project's manifest and this computer's config, and in `sources` whether each comes from that file,
  from the `[defaults]` of this computer's config, or from egregore.
- `configPlaces()` (`places`: this computer, then each project of the machine config, each with every setting that
  egregore reads, its triage rules, lints, instruction files, templates, issue templates, the `placeholders` that the person added, skills, commands and `archons`). It is a lot to take on
  each render, so compare `configRevision()` first, which counts the changes. `previewConfig(changes)` resolves with what
  changes would do: the places and files after them, the lines each file gains and loses, and why egregore would refuse
  them. It writes nothing. `saveConfig(changes, seen)` writes them to all of their files or to none, and keeps comments.
  `seen` is the `before` text of each file in the preview, and the save rejects when a file has changed since. Undo a save
  with `{path, text: before}` for each of its files. An archon's `path` and `key` say where a change to one of its settings
  goes. `projectAt(folder)` resolves with the main checkout of a folder's
  repository and the name that `[projects]` gives it. These functions concern this computer alone. The shipped `config`
  and `archons` mods are the pages that use them.
- `needsKey()`: whether a project needs a key that is missing or locked. It is false while no
  daemon runs. `keys_page()` from the module `egregore-ui` keeps the place where the window draws the keys itself. It
  takes nothing and tells nothing, and only the last one drawn shows the keys. Never ask for a key or a password in a mod.
- `prompts()` (`prompts`: every prompt egregore sends and every skill it gives its agents; `placeholders`: what each
  `{placeholder}` stands for; `templates`: the texts a person can edit, as egregore ships them).
- `daemon()` (`polling`: "polling", "paused" or "stopped"; `stopping` and `stopped`: how many agents that were asked to
  stop are still on their step, and how many rest; `change`: the last `setDaemon`, while it can be undone), `inbox()` (`threads`: the open threads of egregore's Inbox in
  ranked order, each with its `reminder`, or null; leave out those that have one. `parent_ref` is what it is about and
  `parent_kind` whether that is an "issue" or a "pull_request", or null when unknown) and `thread(id)` (`thread`: one thread, open or not, with its `messages`, `attachments` and spec
  text).
- `work()` (`issues`: the queue and what is in progress in every project egregore polls, each with its `step`,
  the `conditions` it waits for, the `labels` of its tracker, and `unique_key`, which is false when a pull request can
  have the same number, and `actions`, the functions below that the daemon takes for it now), `workItem(id)` (`item`: one issue with its pull request, agents, latest spec,
  questions and history) and `graph(project)` (`graph`: the dependency graph of one owner/repo). An issue that
  egregore would act on while the daemon is paused or stopped has the condition `polling_paused`.
- `usage()` (`harnesses`: each harness that a role runs on or that was used in the last 7 days, with its `limits`, its
  running `cooldowns`, and the output `tokens` of each role). A harness whose limits nothing reports has none.
- `mentionNames()` (`names`: who a reply can reach with `@`, which is the aeon when the machine config turns it on, the agents that run, and the archons.
  Each has its `name` without the `@`, its `kind`, what it is `about`, and the `project` of an agent).
- `mergedPullRequests(count)` (`pull_requests`: the newest merged pull requests of the projects egregore polls, at most
  `count`). Each `count` is a read of its own, so keep the rows of the smaller one on screen until the larger one has
  some.
- `workForOperator()` (`work`: the pull requests held for the operator, then the issues that triage marked under-specified
  and no agent started, each with the `reasons` triage gave, the `size` of a pull request, and whether the operator
  `pinned` or `dismissed` it). It includes the dismissed ones, so leave them out of a list. `reactToWork(work, "pin" |
  "dismiss")` takes an item of it, and `removeWorkReaction(id, reaction)` takes a reaction off. `undo` holds the last
  reaction while `undo(undo.id)` can take it back.
- `start(id, { skip })`, `pause(id)`, `resume(id)`, `hold(id)`, `release(id)`, `addToQueue(id)` and `removeFromQueue(id)`
  change one issue as the operator, for real: an agent starts or is asked to stop. `id` is that of `work()`. A start and a
  resume take effect when the undo time ends, and the others at once. Each resolves with the id that `undo(id)` takes, and
  rejects as the board functions do. Draw a button for an action only while the issue's `actions` has it. `skip` lists
  "triage", "slots", or both. A start that skips slots can go past the limit of a harness and use up its allowance.
- `issueChanges()` (`changes`: each change of an issue that `undo` can take back, and those that the daemon did not apply
  before it stopped, which `sendAgain(id)` sends). `issuesOutsideQueue(query)` resolves with the open issues that the queue
  does not list, and `bringBackRemoved(project)` lets the filter decide again about those that the operator removed. The
  shipped `add-issue` mod is the dialog that adds one, and `mod.open {"name": "add-issue"}` opens it.
- `approvePullRequest(work)` and `sendBackPullRequest(work)` answer a held pull request of `workForOperator()` as the
  operator, for real: the first posts an approving review on the forge in their name, and the pull request can merge
  after it. Pass the item that you drew, since its `revision` names the version that they saw. Both take effect when the
  undo time ends. `pullRequestChanges()` (`changes`) lists those that `undo(id)` can take back, and those not applied,
  with the `reason`, which `sendAgain(id)` sends.
- All these daemon functions are read every 2 seconds and carry `running` (the daemon answered) and `error` (why
  the value is not current, else null). The daemon is asked for each only while a loaded copy reads
  it. Right after the daemon starts, `work()`, `workItem()`, and `workForOperator()` say in `error` that it has not read its projects yet,
  and `graph()` gives a null graph. Without a daemon they keep their last value and say "The daemon is not running." A
  copy in a pane of a space on another machine gets an error instead, and so does `handleLink` for a click there.
  A copy outside every tab (a sidebar, header, popup or floating block) reads this computer's daemon.
- `reply(thread, body)`, `answer(attachment, answer)`, `react(target, reaction)`, `removeReaction(thread, reaction)`,
  `remind(thread, when)`, `removeReminder(thread)`, `reactToWork(work, reaction)`, `removeWorkReaction(id, reaction)`,
  `undo(id)`, and `sendAgain(id)` change the board as the operator. The daemon holds a reply or an answer for the undo
  time (`undo_secs` in the machine config) before it applies it, and `waitingAnswers()`, which only reads, lists what it
  holds. A reminder (`when`: "in_an_hour", "tomorrow_morning", or "when_something_changes") is set at once, and `undo`
  takes it back. Each function
  that changes the board returns a promise that rejects with the reason, so always handle it. Call them from an event such as a click, never from `render`.
  The shipped `undo` mod draws the bar with the Undo button.
- `recordEngagement([{ thread, kind }])` records what the operator opened, passed over, and answered, which the order of
  the Inbox learns from. A page that lists threads records it, and a copy that only counts does not.
- `archons()` (`archons`: what each archon that the daemon runs does, with its next wake, its mail and its last 8 wakes;
  `changes`: what you did to one, while `undo` can take it back). `wakeArchon(name)`, `messageArchon(name, text)` and
  `dismissMail(name, item)` resolve with the id that `undo(id)` takes. A wake and a message reach the archon when the undo
  time ends, and a dismissal applies at once. They reject as the board functions do. `openArchonTerminal(name)`
  resolves with the address of the archon's terminal, and starts one that resumes its session when none is open. Its
  terminal has the label `egregore.archon`. `name` is the `full_name` that `configPlaces()` gives the archon.
- To replace the Inbox page, clone it with `mod.clone {"name": "inbox"}` or write a mod with its own `page` in
  `mod.json`. It needs only the functions above. egregore restores the shipped `inbox` folder on every start, so both
  pages are in the sidebar.
- `setDaemon("polling" | "paused" | "stopped")` plays, pauses, or stops this computer's daemon, for real: agents start,
  or are asked to stop. Pause and Stop apply at once, and Play when the undo time ends. `undo(id)` takes the change back.
  The id is null when nothing changed. It rejects as the board functions do. The shipped `daemon-buttons` mod draws
  the three buttons.
- `queryMetrics(sql, { since, project })` runs one `select`, joins included, over the tables that `MetricsTables` in
  `egregore.d.ts` lists: `skill_uses`, `tokens`, `sessions`, `tool_calls`, `reviews`, `answers`, `snags`, `issues`,
  `pull_requests`, `runs`, `step_changes`, `skills`, and `usage_limits`. It resolves with `columns`, `rows` (arrays in the order of
  `columns`), and `cut_short`. `:since` and `:project` are parameters of every query, so write
  `where day >= :since and project = coalesce(:project, project)`. A query is stopped after 5 seconds. It resolves once, so
  call it from an event, a timer, or the first render, and never on each render. Every number of tokens or uses is a sum
  for a day, so add them up with `sum`. Issues and pull requests are values such as `egregore#528`, which join tables.
- `queueChoices(project)` reads what the open issues of a project offer a `[queue]` filter: how many there are (`open`),
  their `labels` and `creators`, and the `statuses` that the tracker has. `countPassingFilter(project, queue)` counts the
  open issues that pass a `[queue]` table, which need not be saved. Both ask the tracker, so call them as `queryMetrics`,
  and only after something changed. They reject after 30 seconds without an answer. The Filter panel of the shipped `home`
  mod uses both.

## herdr-core (`hc`)

`egregore-ui --skill` prints the manual for driving this window;
`hc --skill` prints the manual for running and coordinating programs and agents,
including a small herdr-core skill you can install with the user's permission.
`egregore-ui commands` lists app commands and arguments without needing an open window.

- `hc ls --json`, `hc read t3 --lines 50`, `hc run --json --cwd <dir> --label k=v -- <cmd>`,
  `hc label t3 k=v`, `hc send t3 "text"`, `hc wait t3`. `hc --help` for all.
- Other machines: `hc machine ls`; `hc run --on <machine> ...` starts a
  terminal there (`vps/t7`), `hc exec --on <machine> git status` runs one
  command there and prints exactly its output.

## Keep in mind

- A task's `cx` belongs to the copy that started it: `cx.notify()` redraws
  that copy, even when another copy woke it (a shared promise).
- One mod per idea. Don't edit `AGENTS.md` or the `.d.ts` files (the app
  rewrites them). Don't touch other mods unless the request
  needs it.
