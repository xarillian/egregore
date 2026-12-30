# Mod API changelog

<!-- Written by the egregore app on every start. Edits here are overwritten. -->

What to change in a mod for each version of the mod API, the newest version first. The version goes up only when a
change can break a mod, so an entry lists what was removed, changed, or deprecated, and what to use instead. A deprecated
function works until the next version. Functions that are only added are in the `.d.ts` files beside this one.

After you update a mod, set `api_version` in its `mod.json` to the version that it now needs, and run
`egregore-ui check` on its folder.

## Version 1

The first numbered version. It covers the modules `herdr`, `egregore`, and `gpui-kit`.

- **Removed:** nothing.
- **Changed:** nothing.
- **Deprecated:** nothing.
