# Layouts and mods

You can change the whole window, not just its colors. Layouts arrange it; mods draw the panels inside it.

Read the [layout and mod guide](../defaults/AGENTS.md). This is the same guide egregore writes into your app home on every start, so people and agents work from one source of truth.
It covers layouts, settings, keys, overlays, mod code and the app API.

For live folder updates, `watchFolder(path)` returns an awaitable promise with
`cancel()`. Keep the promise and cancel it when the folder is no longer shown;
it resolves with `[]` and releases that call without stopping other mods' watches.

The generated `herdr.d.ts`, `egregore.d.ts`, and `gpui-kit.d.ts` beside your installed guide describe the full API for your version. What egregore adds, such as its config and daemon, is in the module `egregore`.

The mod API has one version, and `"api_version"` in `mod.json` names the one a mod needs. The window does not load a mod that names a version it does not support, and says which one the mod needs.
The [mod API changelog](../defaults/mod-api-changelog.md) says what to change for each version. `egregore-ui check` names the deprecated functions a mod uses, which work until the next version.

Start with Settings for fonts, colors and sounds.
For deeper changes, duplicate a shipped layout or mod from the command palette, then edit the copy.
Shipped files update on start; personal copies do not.
A mod can add its own entries to the command palette with a `palette` list in its `mod.json`,
and its own page to the sidebar with `page`.
Save to reload. Check for errors, even when the old screen still looks fine.

```sh
egregore-ui check ~/.config/egregore-ui/mods/my-panel
egregore-ui status
```

The check loads a mod and renders it once. It does not replace looking at the result in the window.

Mods can run programs, read files and use the network. Only install code you trust.
See [security and privacy](security.md).

[Back to egregore](../README.md)
