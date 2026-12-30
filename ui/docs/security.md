# Security and privacy

## Mods have your access

A mod is trusted JavaScript running inside egregore. It can run programs with your environment, fetch URLs and read files.
The built-in file API limits writes to the app home, but a mod can run a program to write elsewhere. That is not a security boundary.
Mods can also run programs on connected machines.

There is no permission prompt for each program or network request. Read a mod before installing it, and treat it like a shell script you would run yourself.
Layouts can load mods. Check those references too.

## Keys and passwords

The Keys page and the request to unlock a password manager are native parts of the window. What you type there does not reach a mod, the shared state, or a log, and egregore's daemon saves it.
This protects against accidents, not against a mod. A mod can read a saved key, and it can draw a request that looks like egregore's. Type a password only in a window whose mods you trust.

## What stays on disk

The default app home is `~/.config/egregore-ui`, including on macOS and Windows (under your user home).
`XDG_CONFIG_HOME` changes the config root. `EGREGORE_UI_HOME` selects an app home directly and takes precedence.

This folder holds your settings, keys, layouts, mods, generated agent guide and API types.
It also holds mod data, shared state, window positions, and this screen's focus and zoom.
Mods may store sensitive data here. egregore does not encrypt this folder.
The [installed guide's file map](../defaults/AGENTS.md#the-files) explains the files.

Spaces, tabs and splits are stored in each machine's core document, not in the app home.
Terminals and their output belong to [herdr-core](https://github.com/herdrdev/herdr-core).
Removing the app home does not stop the core or erase its data.

The app exposes a local control socket in its home so agents can inspect and drive the window.
Treat access to that home as access to the window and its commands.
Remote connections use SSH through the core.

[Back to egregore](../README.md)
