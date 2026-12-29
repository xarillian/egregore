# The window

`egregore-ui` is a native GPUI client of [herdr-core](https://github.com/herdrdev/herdr-core), forked from Herdr's desktop app. It is a Cargo workspace of its own. The repository's `AGENTS.md` applies here too, except for the workspace lints.

## Compatibility

Herdr and egregore share each machine's `herdr-app` document in herdr-core, which holds the spaces, tabs, and splits. An unmodified Herdr must still parse what egregore writes there.

The mod API (`gpui-kit.d.ts`, `defaults/herdr.d.ts`, and `defaults/egregore.d.ts`) is locked in `api/` and `api/released/`. After adding to it, run `cargo xtask ui api` so the new declarations show up in the diff. A change that breaks existing mods fails `cargo xtask ui mods` until the maintainer agrees and `cargo xtask ui api --bless` records it. Mods still import the module `herdr`, so that mods written for Herdr load here. A function that egregore adds for mods goes in the module `egregore`, never in `herdr`, so that it cannot collide with what Herdr adds there.

## What belongs in the app

The app's core (the model, the shared document, commands, and mod APIs) stays small. A feature belongs in a mod unless one of these holds:

1. The app itself acts on it: it changes what the app does, not only how something looks.
2. Only the app can see it, such as a change that happens while no mod is watching.
3. A mod cannot do it correctly, even with care.

## Guides to keep current

- `src/SKILL.md` is what `egregore-ui --skill` prints. Update it with agent-facing behavior.
- `defaults/AGENTS.md` is written into `~/.config/egregore-ui` on every start, and is how agents learn what the window can do. A change to a command, setting, layout or mod feature, or file updates it in the same commit. `cargo xtask ui check` tests that it names every command and `settings.json` key.
- `docs/commands.md` is generated. Run `cargo xtask ui docs` after changing a command.

## What ships in the box

`defaults/` is built into the app: mods, `layouts/*.json`, `keys.json` (Linux, Windows) and `keys.macos.json`. Shipped layouts and mods are replaced on start, and edited versions are moved to personal copies. `keys.json` is installed when missing. A file that matches an earlier shipped original byte for byte is upgraded, and an edited one is never replaced. Keep originals in `src/keys/shipped/` when changing defaults.

## Platform differences

Gate per OS only where the OS behaves differently. A one-line `cfg!(windows)` next to the quirk is fine, with a comment saying why. Anything bigger goes behind one small module per concern. Give the quirk a test on its platform.

## Running it

Never run a bare `target/*/egregore-ui` on a machine where you also use the app without `EGREGORE_UI_HOME` pointing at a scratch home: it opens a second window on your real setup. Subcommands and `--help` only talk. Never stop, signal, or restart someone else's app or core.

On Linux, test changes in the sandbox: `scripts/sandbox up`, then `do <command> [json]`, `status`, `shot` (screenshot), `move|click|drag` (pointer input, window px), `type`, `key <keysym> [Control_L ...]`, `hc ...`, `restart`, `down`. It has its own core, home, and headless display under `/var/tmp/egregore-ui-sandbox`, so nothing pops up on your screen. Never fake input on a real display.
